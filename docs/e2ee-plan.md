# End-to-end encryption (E2EE) plan

Status, 2026-12-14: E0–E7 done (crypto, folder metadata, account keys,
engine read and write paths, migration, file drop, sharing, GUI,
acceptance), each proven against the official client's own code; the
matrix of §8.3 is scripted in `tools/itest/run-e2ee.sh`, and the rows
that cannot be proven here are listed there with the reason. With keys,
encrypted folders are synced both ways; without keys they stay
blacklisted as before.

Goal: end-to-end encryption the way the official client does it, so that a
folder encrypted by `nc-client`/`ncsyncd` is readable by the official
desktop client, the mobile apps and the web, and the other way round, with
no change of format. In order of priority:

1. **Read** what other clients encrypted: set up the account's keys from the
   server with the 12-word mnemonic, list encrypted folders under their real
   names, download and decrypt files.
2. **Write**: upload, create folders, delete, rename inside encrypted
   folders; encrypt an empty folder; keep the metadata format the server
   advertises (v1.2 or v2.x).
3. **Share** an encrypted folder with another user (metadata v2 `users`).
4. **Generate** a new key pair on an account that has none (first device).

Same rule as the rest of the port: ISO semantics with the official client.
That means the same metadata JSON (field names, base64 shapes, the
"ciphertext|iv" compatibility form, gzip, the CMS signature), the same OCS
calls with the same headers, the same journal columns (`e2eMangledName`,
`isE2eEncrypted`, `e2EeLockedFolders`), and the same keychain entries
(`<user>_e2e-private`, `_e2e-certificate`, `_e2e-public`, `_e2e-mnemonic`),
so that a takeover keeps E2EE without asking the mnemonic again. Crates
follow [crates-vs-port.md](crates-vs-port.md); tests follow
[test-parity.md](test-parity.md).

**Interop is the critical risk.** A format slip does not fail loudly on our
side: it makes files unreadable for every other client, or worse, makes the
other clients drop a file from the metadata. Every phase that writes a
format ends with a proof against upstream code (§8).

Reference: [nextcloud/desktop](https://github.com/nextcloud/desktop) tag
**v34.0.5** (commit `62ebad6043b1e7c8e319f41be25d41f5a2c733e5`), `UP/` below
(`~/.cache/claude-work/nextcloud-desktop-34.0.5`). The server side is the
`end_to_end_encryption` app (2.6.0 on Nextcloud 34.0.7, `api-version`
**2.1**) and the RFC
[end_to_end_encryption_rfc v2.1](https://github.com/nextcloud/end_to_end_encryption_rfc/blob/v2.1/RFC.md).
Crate versions were checked on crates.io on 2026-12-13.

Contents:

1. [Summary](#1-summary)
2. [Upstream architecture](#2-upstream-architecture)
3. [Formats in detail](#3-formats-in-detail)
4. [What already exists in our code](#4-what-already-exists-in-our-code)
5. [Crypto crates](#5-crypto-crates)
6. [Where the code goes](#6-where-the-code-goes)
7. [User interface](#7-user-interface)
8. [Test strategy and interop proofs](#8-test-strategy-and-interop-proofs)
9. [Phased implementation plan](#9-phased-implementation-plan)
10. [Decisions](#10-decisions)
11. [Risks](#11-risks)

---

## 1. Summary

### 1.1 Shape of the work

Upstream E2EE is about 7 000 lines in `UP/src/libsync` plus the GUI parts:

| Upstream file | Lines | What |
|---|---:|---|
| `clientsideencryption.cpp/.h` | 3 260 | `EncryptionHelper` (AES-GCM, PBKDF2, RSA, gzip, streaming decryptor), `ClientSideEncryption` (account keys: keychain, server, CSR, mnemonic), `CertificateInformation`, CMS sign/verify |
| `clientsideencryptionprimitives.cpp` | 152 | OpenSSL RAII wrappers |
| `clientsideencryptiontokenselector.cpp` | 249 | PKCS#11 hardware tokens (out, D1) |
| `clientsideencryptionjobs.cpp` | 542 | OCS jobs: meta-data GET/POST/PUT/DELETE, lock/unlock, encrypted flag, public/private key, CSR |
| `foldermetadata.cpp` | 1 273 | metadata v1.0 → v2.1: parse, generate, users, filedrop, signature |
| `encryptedfoldermetadatahandler.cpp` | 397 | fetch (folder id via PROPFIND, GET meta-data), lock, upload (POST/PUT), unlock |
| `rootencryptedfolderinfo.cpp` | 45 | where the top-level encrypted folder is (v2 keys live there) |
| `propagateuploadencrypted.cpp` | 198 | upload: metadata first, keep the lock, file PUT with `e2e-token` |
| `propagatedownloadencrypted.cpp` | 122 | download: find the file's key/IV in the metadata, decrypt the temp file |
| `basepropagateremotedeleteencrypted.cpp`, `propagateremotedeleteencrypted.cpp`, `propagateremotedeleteencryptedrootfolder.cpp` | 477 | delete inside an encrypted folder; delete of a top-level encrypted folder |
| `encryptfolderjob.cpp` | 151 | "Encrypt" on an empty folder: set the flag, store empty metadata |
| `updatee2eefoldermetadatajob.cpp`, `updatemigratede2eemetadatajob.cpp` | 260 | `UPDATE_ENCRYPTION_METADATA`: migrate 1.x → 2.0, consume a file drop |
| `updatee2eefolderusersmetadatajob.cpp` | 368 | add/remove a user on a v2 top-level folder (sharing) |
| `discoveryphase.cpp` (E2EE parts), `discovery.cpp` | ~300 | fetch metadata while listing, mangled names, encryption status, blacklist when E2EE is not set up |
| `propagateremotemkdir.cpp`, `propagateremotemove.cpp`, `propagateupload*.cpp`, `owncloudpropagator.cpp` (E2EE parts) | ~250 | mkdir with a random name, moves, `e2e-token` header, parallelism |
| `wordlist.cpp` | 2 080 | the BIP-39 English list |
| GUI: `accountsettings.cpp`, `folderstatusmodel.cpp`, share dialog, `filedetails` | ~600 | set up, mnemonic, encrypt, forget, share |

Our engine was ported with E2EE left out on purpose: every E2EE branch was
reduced to the outcome "E2EE is not set up" (encrypted folders go to the
selective sync blacklist, like the official client before the user sets up
E2EE). So the work is a new crypto layer, a new account-level state, and
restoring the E2EE branches of discovery and propagation.

### 1.2 Recommended decisions (details in §10)

| Topic | Recommendation |
|---|---|
| Keys | Software keys with the 12-word mnemonic only. PKCS#11 hardware tokens out (D1). |
| RSA | **aws-lc-rs** (already in the tree through rustls): RSA-2048 generation, OAEP SHA-256/MGF1-SHA-256, PKCS#1 v1.5 SHA-256 signatures (CSR, CMS), constant-time. Not the `rsa` crate (D2). |
| AES-GCM | RustCrypto **aes-gcm** 0.11 for buffers (16-byte IVs are non-standard: aws-lc-rs only does 12), and a streaming GCM on RustCrypto **aes** + **ghash** for files, cross-checked against aes-gcm and OpenSSL (D3). |
| PBKDF2, gzip, word list | **pbkdf2** 0.13 (+ hmac, sha1, sha2), **flate2** on the zlib-rs backend already in the tree, the BIP-39 list ported as data (D4). |
| X.509, CSR, CMS | RustCrypto **x509-cert** 0.3, **der** 0.8, **spki** 0.8, **cms** 0.3 (types only); the signing and verification steps ported from OpenSSL's `CMS_sign`/`CMS_verify` behaviour with aws-lc-rs doing the RSA (D5). |
| JSON for signatures | A small `QJsonDocument::toJson` emulation (compact and indented, key order, number and string formatting), because the v2 signature covers re-serialised JSON (D6). |
| Metadata versions | Read 1.0, 1.1, 1.2, 2.0, 2.1. Write what the server capability says, like upstream: 1.2 below API 2.0, otherwise v2 with the capability's version string ("2.1" today) (D7). |
| Crate layout | New crate **`nc-e2ee`** (pure: crypto, metadata, no I/O, no async); OCS jobs in `nc-dav`; account state in `nc-dav::Account`; init and keychain in `nc-daemon`; engine branches in `nc-sync` (§6). |
| Upstream bugs found | Kept where they are format (e.g. triple base64 of the 1.x metadata key); fixed where they only hurt us and nothing on the wire changes (stale lock token is unlocked with its real value, §3.9), always written down. |
| Order | Crypto + metadata offline first, with an upstream oracle (E1–E2); then keys on a real server (E3); then the read path (E4), the write path (E5), sharing and GUI (E6), and the interop matrix (E7). |

### 1.3 What a user sees today

`ncsync`/`nc-client` sync an account that has encrypted folders exactly like
the official client with E2EE not set up: the encrypted folders are added to
the selective sync blacklist and listed in
`E2eFoldersToRemoveFromBlacklist` (`crates/nc-sync/src/discovery.rs:1440`,
`check_and_update_selective_sync_lists_for_e2ee_folders`), and an upload
into an encrypted folder fails with "Cannot modify encrypted item because
the selected certificate is not valid." This plan replaces that with real
E2EE, and when E2EE gets set up the folders listed there are removed from
the blacklist and synced (upstream
`AccountSettings::slotPossiblyUnblacklistE2EeFoldersAndRestartSync`).

---

## 2. Upstream architecture

### 2.1 Account level: `ClientSideEncryption`

One per account (`Account::e2e()`). State: the mnemonic, the
`CertificateInformation` (certificate PEM + private key PEM), other
certificates (hardware only). `isInitialized()` = mnemonic not empty;
`canEncrypt()`/`canDecrypt()` follow. `paddingMode()` is
`RSA_PKCS1_OAEP_PADDING` for software keys (PKCS#1 v1.5 only for tokens).

`initialize()` (`clientsideencryption.cpp:1023`), when the capability says
E2EE is available:

1. keychain `<user>_e2e-certificate` → else `<user>_e2e-public`
   (`fetchPublicKeyFromKeyChain`) → else server.
2. keychain `<user>_e2e-private` → keychain `<user>_e2e-mnemonic` →
   `checkServerHasSavedKeys()`: GET `public-key` and GET `private-key` must
   both answer 200, otherwise `failedToInitialize()` (forget local keys).
3. Server path (`getPublicKeyFromServer`): GET `public-key` →
   `ocs.data.public-keys[davUser]` is the user's **certificate** PEM.
   - 404: no keys yet. If the account allows key generation
     (`e2eEncryptionKeysGenerationAllowed`, set by the GUI action), generate:
     RSA 2048, CSR (subject `C=DE, ST=Baden-Wuerttemberg, L=Stuttgart,
     O=Nextcloud, CN=<davUser>`, SHA-256), mnemonic of 12 distinct random
     words, store mnemonic, private key, public key in the keychain, POST the
     CSR (`public-key`, form `csr=`), check the returned certificate matches
     the key (`X509_check_private_key`), then `fetchAndValidatePublicKeyFromServer`.
   - 200: `fetchAndValidatePublicKeyFromServer`: GET `server-key`, check the
     certificate against it (see quirk §3.8), then either
     `getPrivateKeyFromServer` (GET `private-key`, ask the mnemonic, decrypt,
     check an RSA round trip, store all three in the keychain) or, when we
     just generated the key, `encryptPrivateKey` (PBKDF2 + AES-256-GCM, POST
     `private-key`, form `privateKey=`).
4. `forgetSensitiveData()` deletes the three keychain entries and the state.

The base URL is `ocs/v2.php/apps/end_to_end_encryption/api/v1/` when the
capability `api-version` < 2.0, `api/v2/` otherwise (`e2eeBaseUrl`).

### 2.2 Folder level: `FolderMetadata` and its handler

`EncryptedFolderMetadataHandler` gets the folder's file id with a PROPFIND
(depth 0, `resourcetype` + `oc:fileid`), GETs `meta-data/<fileId>`
(`format=json`, `OCS-APIREQUEST: true`, the v2 signature comes back in the
`X-NC-E2EE-SIGNATURE` header), builds a `FolderMetadata`, and to write:
POST `lock/<fileId>` (v2: `X-NC-E2EE-COUNTER: <counter+1>`) → token in
`ocs.data.e2e-token` (also stored RSA-encrypted in the journal table
`e2EeLockedFolders`), POST (new) or PUT (update) `meta-data/<fileId>` with
the form `metaData=<percent-encoded JSON>`, the `e2e-token` (query for
POST/PUT on v1, header on v2… see §3.6) and the signature header on v2,
then DELETE `lock/<fileId>` with the `e2e-token` header (`?abort=true` to
roll back).

v2 keeps the metadata key and the user list **only in the top-level
encrypted folder**; nested folders are encrypted with the same key, so the
handler of a nested folder first fetches the root's metadata
(`RootEncryptedFolderInfo`, `FolderMetadata::startFetchRootE2eeFolderMetadata`).

### 2.3 Engine

- **Discovery** (`discoveryphase.cpp:520-745`): a directory whose PROPFIND
  says `nc:is-encrypted=1` gets its metadata fetched after the listing;
  every child found in the metadata gets `_isE2eEncrypted`, its
  `e2eMangledName` (the server path) and its real name. The top-level
  encrypted folders of the sync are collected (`_topLevelE2eeFolderPaths`)
  so nested folders know their root. A v2 folder whose signature is missing
  is an error. Metadata older than the server's version marks the folder
  `encryptedMetadataNeedUpdate` → `CSYNC_INSTRUCTION_UPDATE_ENCRYPTION_METADATA`.
- **Download** (`PropagateDownloadEncrypted`): GET the mangled path, then
  AES-128-GCM-decrypt the temp file with the key/IV of the metadata entry.
- **Upload** (`PropagateUploadEncrypted`): fetch the parent metadata, reuse
  or create the entry (16-byte key, random UUID hex name, MIME type), new
  16-byte IV each time, encrypt into a temp file, add the entry, upload the
  metadata **keeping the lock**, PUT the encrypted file with `e2e-token`,
  unlock. Uploads in an encrypted folder are not parallel.
- **Mkdir** (`PropagateRemoteMkdir`): MKCOL the random name with
  `e2e-token`, add a directory entry to the parent, for v2 store the new
  folder's empty metadata.
- **Delete** (`PropagateRemoteDeleteEncrypted`): lock the parent, remove
  the entry, DELETE with `e2e-token`, upload the metadata, unlock. A
  top-level encrypted folder (`…RootFolder`) is deleted after removing
  its nested entries.
- **Move/rename**: inside an encrypted tree a move becomes delete + new
  upload (`discovery.cpp` `isE2eeMove`, ported in our discovery already),
  except the cfapi online-only case.
- **Encrypt folder** (`EncryptFolderJob`, from the GUI): PUT `encrypted/<id>`,
  mark the journal record `EncryptedMigratedV2_0`, store empty metadata.
- **Update metadata** (`UpdateE2eeFolderMetadataJob`): migration to the
  server version, file drop consumption, users update.

### 2.4 GUI

Account settings show an E2EE panel: "Set up encryption" (allow key
generation and run `initialize`), the mnemonic dialog after generation,
"Display mnemonic", "Forget encryption setup" (keychain cleared, encrypted
folders removed from this device), "Encrypt" in the folder context menu
(only for an empty folder, with a VFS warning), and E2EE sharing in the
share dialog (v2: adds the recipient to the metadata users).

---

## 3. Formats in detail

All of these are what the bytes on the server look like, checked line by
line against `UP/` (references in brackets).

### 3.1 Symmetric encryption of strings (`encryptStringSymmetric`, :669)

AES-**128**-GCM, key = the 16-byte metadata key, **16-byte random IV**,
tag 16 bytes. The plaintext is `base64(data)`. Output:
`base64(ciphertext || tag) + "|" + base64(iv)`. Decryption also accepts the
old format, where the parts are separated by `fA==` (base64 of `|`) and
there is no literal `|` (`splitCipherParts`, :113). Used by the 1.x
per-file `encrypted` blobs.

### 3.2 Private key on the server (`encryptPrivateKey`, :313; :2219)

- passphrase = mnemonic with spaces removed, lower-cased;
- salt = 40 random bytes;
- key = PBKDF2-HMAC-**SHA256**, 600 000 iterations, 32 bytes;
- AES-**256**-GCM, **12-byte IV**, tag 16 bytes;
- plaintext = `base64(PEM of the PKCS#8 private key)`;
- output = `base64(ct||tag) | base64(iv) | base64(salt)`.

Decryption tries SHA-256/600 000, then SHA-1/600 000, then SHA-1/1 024
(older clients), and the old `fA==` format (`decryptPrivateKey`, :2254).
The decrypted key is checked with an RSA round trip of 64 random bytes
(`checkEncryptionIsWorking`).

### 3.3 RSA (`encryptStringAsymmetric`/`decrypt…`, :746-857)

RSA-2048 keys generated locally. Software keys use **OAEP with SHA-256 and
MGF1-SHA-256**. Results are returned base64-encoded; decrypting returns
`base64(plaintext)`, and callers decode it (sometimes several times, §3.4).

### 3.4 Metadata 1.x (`setupExistingMetadataLegacy`, `encryptedMetadataLegacy`)

```
{ "metadata": { "version": 1.2, "metadataKey": "<b64>", "checksum": "<hex>" },
  "files": { "<uuidhex>": { "encrypted": "<3.1 blob>", "initializationVector": "<b64>",
                             "authenticationTag": "<b64>" } },
  "filedrop": { … } }
```

- `metadataKey` = `base64(RSA-OAEP(pub, metadataKey16))` **base64-encoded
  once more** (`encryptDataWithPublicKey(...).toBase64()`), so reading
  decodes three times (:298: "fromBase64() multiple times just to stick
  with the old wrong way"). 1.0 used `metadataKeys` {index: key} with two
  decodes, last index wins.
- `encrypted` decrypts (3.1) to `{"key","filename","mimetype"}`; directories
  have MIME `httpd/unix-directory` (`inode/directory` is rewritten).
- `checksum` = hex SHA-256 of `mnemonic-without-spaces || sorted encrypted
  file names || metadataKey field` (UTF-8). Checked for ≥ 1.2.
- `version` is the capability **number** (JSON number 1.2).

### 3.5 Metadata 2.x (`setupExistingMetadata`, `encryptedMetadata`)

Outer JSON (uploaded as `toJson()` indented, Qt style):

```
{ "metadata": { "ciphertext": "<b64(gzip→AES-128-GCM)>|<b64 nonce>",
                "nonce": "<b64 16 bytes>", "authenticationTag": "<b64>" },
  "users": [ { "userId": "...", "certificate": "<PEM>",
               "encryptedMetadataKey": "<b64 RSA-OAEP(metadataKey16)>" } ],   // top-level only
  "filedrop": { … },                                                          // optional
  "version": "2.1" }                                                          // capability, 'f',1
```

Inner JSON (compact, gzipped, then encrypted with the metadata key):

```
{ "counter": N, "files": { "<uuidhex>": { "key", "filename", "mimetype",
  "nonce", "authenticationTag" } }, "folders": { "<uuidhex>": "<name>" },
  "keyChecksums": [ "<hex sha256(metadataKey)>", … ] }     // top-level only
```

- A new metadata key is made on every user add/remove and when migrating
  from 1.x; its SHA-256 hex is **added** to `keyChecksums`, never removed.
  Reading checks that SHA-256 of the key is in `keyChecksums` (or the list
  is empty).
- `counter` is the previous counter + 1 on every write; the same value goes
  in the lock request header `X-NC-E2EE-COUNTER`.
- `nonce` (2.x) vs `initializationVector` (1.x) for files; reading accepts
  both.
- Names are validated (`isOriginalFilenameValid`: not empty, not `.`/`..`,
  no `/`, `\`, NUL, and `cleanPath("/"+name)` unchanged).
- **Signature** (`prepareMetadataForSignature`, :1053): the outer object
  without `filedrop` and without `users[].encryptedFiledropKey`, serialised
  `toJson(Compact)`, then **base64**; the CMS is computed over that base64
  text. CMS = OpenSSL `CMS_sign(cert, key, NULL, data, CMS_DETACHED)`
  (SHA-256, signed attributes, signer certificate included), DER, base64 →
  header `X-NC-E2EE-SIGNATURE`. Verification
  (`verifySignatureCryptographicMessageSyntax`, :1467) is
  `CMS_verify(..., CMS_DETACHED | CMS_NO_SIGNER_CERT_VERIFY)` plus "the
  signer is one of the `users[].certificate`" (`CMS_SignerInfo_cert_cmp`,
  issuer and serial). Only the top-level folder's signature is verified.
- Because the signed bytes are *re-serialised* JSON, the reader must
  produce exactly Qt's compact form of what it parsed: keys sorted (UTF-16
  order), no spaces, Qt's string escapes and Qt's number format (D6).

### 3.6 OCS calls (`clientsideencryptionjobs.cpp`)

| Call | Verb + path (under the base URL) | Body / headers | Answer |
|---|---|---|---|
| get metadata | GET `meta-data/<fileId>?format=json` | | `ocs.data.meta-data` (string), header `X-NC-E2EE-SIGNATURE` |
| store metadata | POST `meta-data/<fileId>?format=json` | form `metaData=`; v1: `&e2e-token=` query; v2: `e2e-token` header + signature header | 200 |
| update metadata | PUT `meta-data/<fileId>?format=json` | same | 200 |
| delete metadata | DELETE `meta-data/<fileId>` | `e2e-token` header | 200 |
| lock | POST `lock/<fileId>?format=json` | v2: `X-NC-E2EE-COUNTER` | `ocs.data.e2e-token` |
| unlock | DELETE `lock/<fileId>[?abort=true]` | `e2e-token` header | 200 |
| set/clear flag | PUT/DELETE `encrypted/<fileId>` | | 200 |
| public keys | GET `public-key[?users=<json array>]` | | `ocs.data.public-keys{user: PEM}` |
| sign CSR | POST `public-key?format=json` | form `csr=` | `ocs.data.public-key` (certificate) |
| store public key | PUT `public-key?format=json` | form `publicKey=` | 200/409 |
| private key | GET / POST `private-key[?format=json]` | form `privateKey=` | `ocs.data.private-key` |
| server key | GET `server-key` | | `ocs.data.public-key` |

The exact header vs query placement of `e2e-token` per version is copied
from the job code in E3, not from this table.

### 3.7 Files

AES-128-GCM, 16-byte key, 16-byte IV, tag appended to the file (last 16
bytes of the remote blob) and also stored in the metadata. Remote name: 32
hex characters (`QUuid::toRfc4122().toHex()`). Encryption is streamed in
1 024-byte blocks; the format does not depend on the block size.

### 3.8 Quirks found while reading

- `checkServerPublicKeyValidity` (:1374) reads the server's **public** key
  with `PEM_read_bio_PrivateKey`, which fails, and `X509_verify(cert, NULL)`
  returns −1, which the code treats as valid: the check never fails. We
  run the real check (certificate signed by the server key) and only log a
  warning on failure, so the outcome stays the same (D8).
- The lock token stored in `e2EeLockedFolders` is
  `base64(RSA-OAEP(token))`; reading it back gives `base64(token)`, and
  upstream unlocks with that base64 text, which the server rejects; the
  stale lock then only goes away when it expires. We decode it before the
  unlock; the stored format stays the same (D9).
- `deprecatedGeneratePassword` passes `wordlist.size()` (UTF-16 units) as
  the byte length of `toLocal8Bit()`: identical for ASCII mnemonics, the
  only kind ever generated.

### 3.9 Keychain

Service "Nextcloud" (QtKeychain, `Theme::appName()`), key
`AbstractCredentials::keychainKey(url, user + suffix, accountId)` with the
suffixes `_e2e-certificate`, `_e2e-private`, `_e2e-public`,
`_e2e-mnemonic`; certificates of other users at
`keychainKey(url, userId + "_e2e-certificate_sharing", userId)`. Private
key, certificate and public key are *binary* entries, the mnemonic a *text*
entry; how QtKeychain stores binary data on each backend (Secret Service
attribute or base64, Windows credential blob, macOS) is checked in E3
against our `credentials.rs`, which already reads QtKeychain text items for
the takeover.

---

## 4. What already exists in our code

- **Journal**: all E2EE columns, indexes, `e2EeLockedFolders`,
  `getRootE2eFolderRecord`, `listAllE2eeFoldersWithEncryptionStatusLessThan`,
  `getFileRecordByE2eMangledName` are ported (`crates/nc-journal/src/journal/mod.rs`).
- **Items**: `e2e_encryption_status`, `e2e_encryption_server_capability`,
  `encrypted_file_name`, `is_encrypted()` (`crates/nc-sync/src/item.rs`).
- **Discovery**: PROPFIND `is-encrypted`, `e2e_mangled_name`, the
  `is_inside_encrypted_tree` flag, the E2EE move rule and the blacklist
  path (`crates/nc-sync/src/discovery.rs`, see the `(no E2EE …)` comments).
- **Propagator**: `has_encrypted_ancestor` (parallelism),
  `UpdateEncryptionMetadata` returns no job, bulk upload skips encrypted
  files, `encrypted_file_name` is used for the download info key.
- **Capabilities**: `client_side_encryption_available` /
  `client_side_encryption_version`, both slightly short of upstream (the
  minor version check and `enabled=false → 0.0` are missing; fixed in E3).
- **Credentials**: QtKeychain-compatible `keychain_key` and the
  keyring-core stores (`crates/nc-daemon/src/credentials.rs`).
- **Tests**: `test_lock_file_verify_e2ee_files_use_correct_path`.

Nothing of the crypto, metadata, OCS jobs or account state exists.

---

## 5. Crypto crates

Checked on crates.io on 2026-12-13.

| Need | Candidates | Choice |
|---|---|---|
| RSA-2048 key generation, OAEP SHA-256/MGF1-SHA-256 encrypt/decrypt, PKCS#1 v1.5 SHA-256 sign/verify, PKCS#8/SPKI DER | `aws-lc-rs` 1.18.1 (already built for rustls on all five targets), `rsa` 0.10.0 (pure Rust, crypto-bigint), `openssl` 0.10.82 | **aws-lc-rs**: same primitive family as upstream's OpenSSL, constant-time, FIPS-grade, no new native build. `rsa` 0.10 would be a second RSA implementation and its 0.9 line had the Marvin timing advisory (RUSTSEC-2023-0071). `openssl` would add a system/vendored OpenSSL to five targets for what aws-lc-rs already gives. |
| AES-128/256-GCM with **16-byte IVs** | aws-lc-rs AEAD (12-byte nonces only), `aes-gcm` 0.11.1 (generic nonce size) | **aes-gcm** for buffers: `AesGcm<Aes128, U16>` / `AesGcm<Aes256, U12>`. |
| Streaming AES-128-GCM for files (any size) | none in RustCrypto (aes-gcm is one-shot) | **ported**: GCM over `aes` 0.9 (CTR32 keystream) + `ghash` 0.6, about 120 lines, tested to equal aes-gcm on every length 0…3 blocks and random sizes, and OpenSSL `enc`/upstream oracle on real files. |
| PBKDF2-HMAC-SHA1/SHA256 | `pbkdf2` 0.13.0 + `hmac` | **pbkdf2** with `sha1`/`sha2` 0.11 (already in the tree). |
| gzip of the v2 inner JSON | `flate2` 1.1.11 (backend `zlib-rs`, already in the tree) | **flate2**. Any gzip reader accepts any valid gzip stream, so header bytes need not match KArchive's. |
| X.509 certificates, CSR, names, SPKI | `x509-cert` 0.3.1, `der` 0.8.3, `spki` 0.8.1, `x509-parser` 0.18.1, `rcgen` 0.14 | **x509-cert/der/spki**: typed DER encode and decode, the same family as `cms`. rcgen only issues certificates. |
| CMS SignedData (detached) | `cms` 0.3.0-rc.2 (RustCrypto), `cms` 0.2.3 (der 0.7 generation) | **cms 0.3.0-rc.2, types only** (no `builder` feature): the ASN.1 types; building and checking the SignedData the way OpenSSL does is ported (§3.5, D5). The pre-release is a recorded risk (§11). |
| Random | `getrandom` 0.4 (already in the tree), aws-lc-rs `rand` | **aws-lc-rs::rand** for keys and IVs (one CSPRNG for all key material). |
| Word list | `bip39` 3.0.0 | **ported as data** (2 048 words from `wordlist.cpp`): upstream does not use BIP-39 (no checksum, 12 distinct uniformly drawn words), only its English list; a test checks the list against `UP/src/libsync/wordlist.cpp`. |
| Secret zeroing | `zeroize` 1.9.2 | **zeroize** on the mnemonic, the private key PEM and metadata keys in memory (upstream does not; free hardening, no format impact). |

---

## 6. Where the code goes

- **`crates/nc-e2ee`** (new, `#![forbid(unsafe_code)]`, no async, no I/O
  other than `Read`/`Write` streams):
  `helper.rs` (`EncryptionHelper`: symmetric strings, private key, PBKDF2
  variants, RSA, gzip, streaming file encryption/decryption, the streaming
  decryptor), `cert.rs` (certificate/key parsing, SHA-256 fingerprint in
  upstream's base64 form, CSR), `cms.rs` (sign/verify), `qjson.rs` (Qt JSON
  writer), `metadata.rs` (`FolderMetadata`, all versions, users, filedrop),
  `wordlist.rs`, `keys.rs` (`E2eKeys`: mnemonic + certificate + private
  key, the `isInitialized`/`canEncrypt` rules).
- **`crates/nc-dav`**: `e2ee_jobs.rs` (the OCS calls of §3.6), the account
  holds `Option<Rc<E2eKeys>>` (`Account::e2e()`), capability fixes.
- **`crates/nc-sync`**: the metadata handler, the E2EE branches of
  discovery and propagation, `EncryptFolderJob`, the update jobs.
- **`crates/nc-daemon`**: `ClientSideEncryption` init flow (server +
  keychain), control requests (`e2ee-status`, `e2ee-setup`,
  `e2ee-mnemonic`, `e2ee-forget`, `encrypt-folder`), takeover of the
  official client's E2EE keychain entries.
- **`crates/ncsync`**: `ncsync e2ee setup|status|show-mnemonic|forget`,
  `ncsync encrypt <folder> <path>`; `ncsync sync` gets
  `--e2ee-mnemonic-file` for headless servers (keys fetched from the server
  and decrypted at start, nothing written to a keychain unless asked).
- **`crates/nc-gui`**: the E2EE panel, mnemonic dialogs, "Encrypt", share
  dialog.

---

## 7. User interface

- **CLI** (`ncsync e2ee …`): `status` (initialized? fingerprint, API
  version), `setup` (first device: generates keys and prints the mnemonic
  once; other devices: asks the mnemonic on the TTY or reads
  `--mnemonic-file`), `show-mnemonic` (requires a TTY confirmation),
  `forget` (keychain only; encrypted folders go back to the blacklist).
  `ncsync encrypt` refuses non-empty folders like upstream.
- **GUI**: same as upstream (§2.4), with the mnemonic shown in a copyable
  monospace block and a "I wrote it down" confirmation before closing; the
  mnemonic entry dialog accepts any spacing and case (upstream lower-cases
  and strips spaces).
- **Daemon**: `ncsyncd` never prompts; it reads keys from the keychain (or
  the systemd credential `ncsyncd-<user>-<accountId>-e2e-mnemonic` for
  system instances) and logs that E2EE is not set up otherwise.

---

## 8. Test strategy and interop proofs

### 8.1 Upstream tests to port

| Upstream file | Functions | Plan |
|---|---:|---|
| `test/testclientsideencryption.cpp` | 10 | all, in `nc-e2ee` (uses `e2etestsfakecert*.pem`, copied with their licence files) |
| `test/testclientsideencryptionv2.cpp` | 10 | all; the account/`e2e()` fixture becomes an `E2eKeys` built from the same PEMs |
| `test/testsecurefiledrop.cpp` | 2 | all, with `fakefiledrope2eefoldermetadata.json` |
| `test/teste2eserversetup.cpp`, `teste2efiletransfer.cpp` | 4 | adapted into our real-server itest (they need a live server upstream too) |
| E2EE parts of `testlockfile.cpp` | 1 | already ported |
| FakeFolder engine tests | — | upstream has none for E2EE; we add `rust_only` tests on a FakeServer extended with the end_to_end_encryption OCS endpoints (lock, meta-data, encrypted flag, keys), the way upstream's FakeQNAM would have to |

### 8.2 Oracle: upstream code as the judge

1. **Format oracle** (`tools/e2ee/oracle/`, E1–E2): a small C++ program
   built in the upstream CI image against the oracle build of
   `tools/bench/build-oracle.sh` (`libnextcloudsync` of v34.0.5), calling
   `EncryptionHelper` and `FolderMetadata` directly. Commands:
   encrypt/decrypt private key, encrypt/decrypt string, encrypt/decrypt
   file, parse metadata (prints names, keys, counter, users), generate
   metadata (v1.2 and v2.x, with users and filedrop), sign/verify CMS.
   Every format we write is read back by the oracle, and every format the
   oracle writes is read by us, in a test script run by hand and in CI
   when the oracle exists.
2. **Engine oracle** (`tools/e2ee/build-engine-oracle.sh`, E4–E7):
   `nextcloudcmd-e2ee`, nextcloudcmd patched (like `nextcloudcmd-vfs`) to
   take the account's E2EE keys from files (`NCRS_E2EE_CERT`, `_KEY`,
   `_MNEMONIC`: what `ClientSideEncryption::initialize` reads from the
   keychain; key interop itself is row 1–2), to run `EncryptFolderJob` on a
   path (`NCRS_E2EE_ENCRYPT`), and to override the capability version.
   Everything else is the official libnextcloudsync engine.
3. **Server**: our docker stack only (`tools/guitest/stack.sh`, project
   `ncrs-e2ee`, port 18083), `occ app:install end_to_end_encryption`
   (2.6.0, API 2.1). For metadata 1.2 the client capability is overridden
   to 1.2 on both sides (`NCRS_E2EE_API_VERSION=1.2`, a test-only switch),
   which makes both clients use `api/v1/` and write 1.2.

### 8.3 Interop matrix (E7 acceptance)

| # | Writer | Reader | Metadata | What |
|---|---|---|---|---|
| 1 | ours (setup, first device) | oracle | — | private key decrypts with our mnemonic; certificate matches |
| 2 | oracle / official keys | ours | — | we decrypt the private key made by upstream code |
| 3 | ours | `nextcloudcmd-e2ee` | 2.1 | encrypt folder, files, nested folder, rename, delete → official engine downloads identical bytes and names |
| 4 | `nextcloudcmd-e2ee` | ours | 2.1 | same, the other way |
| 5 | ours / official | each other | 1.2 | same as 3–4 with the 1.2 override |
| 6 | official 1.2 folder | ours with 2.x server | 1.2 → 2.1 | our migration; the official engine reads the migrated folder |
| 7 | ours | official, user B | 2.1 | folder shared to user B (B's keys made by the official code): B decrypts |
| 8 | file drop (oracle-made) | ours | 2.1 | moved into `files`, readable by the official engine afterwards |

The web (Files app E2EE viewer) and the mobile apps are not automated; the
format proofs against upstream code stand in for them, and a manual check
in a browser against the docker stack is listed for E7.

Status (`tools/itest/run-e2ee.sh`, 2026-12-14, NC 34.0.7 +
end_to_end_encryption 2.6.0, API 2.1, Linux):

| # | Status | How |
|---|---|---|
| 0 | proven | format oracle: 1.2 and 2.0 written by each side and read by the other, a 2.0 folder shared to a second key pair (15 checks) |
| 1–2 | proven | keys interop: keys of the official `ClientSideEncryption` read by ncsync with the mnemonic, ncsync's keys read by the official code (same certificate both ways) |
| 3–4 | proven | engine interop: the official engine and ncsync on the same folders (names, bytes, nested folders, 12 MB and 25 MB chunked files, edits, deletes, renames, stale lock) |
| 5 | **not provable on this server** | end_to_end_encryption 2.x answers the v1 endpoints a 1.2 client uses with 403 (metadata) and 500 (lock of a folder without metadata), for the official engine as for ncsync; 1.2 rests on the format oracle (row 0) and the FakeServer tests |
| 6 | proven, with a planted folder | a folder with metadata 1.2 written by nc-e2ee (the format oracle shows it is upstream's format) is stored through the v2 endpoints and its signature file dropped, as a folder of the v1 era has none; ncsync reads it, migrates it (`UpdateMigratedE2eeMetadataJob`) and the official engine reads the migrated folder. A folder really written by an official client through the v1 API needs a 1.x server (not tested) |
| 7 | proven | ncsync adds user B (keys made by ncsync, B's client is the official engine) to `Enc/`, the server share is created; the official engine and ncsync as B read the whole folder (nested folders included), B writes a file the owner reads, ncsync removes B (metadata key rotated) and the owner's trees stay identical |
| 8 | proven | a file dropped the way the server's file drop page does it (public upload link, `PUT …/filedrop` with the link token) is moved into the folder by ncsync (`UpdateE2eeFolderMetadataJob`) and read by the official engine afterwards |
| GUI | proven | egui-mcp walk (`tools/guitest/e2ee.sh`): set up with new keys (mnemonic shown, confirmation required), display mnemonic, encrypt an empty folder, a file synced into it (only mangled names on the server), forget (the folder leaves the device), enter the mnemonic (the folder and the file come back), screenshots |
| web, mobile | **not automated** | no browser or phone in the bench; the formats they read are the ones proven in rows 0–8 |
| Windows | partly | E5's Windows VM run (read and write through `ncsync.exe`); E6/E7 rows not rerun on Windows (same code, no platform branch in the E2EE paths). The 2026-12-14 cfapi run (vfs-plan.md, "E2EE + VFS") set up keys in the real Credential Manager from an interactive session and found that the private key did not fit as UTF-16 text; it is now stored as raw bytes, like QtKeychain |

Not proven anywhere: hardware tokens (out of scope, D1), and a secure
file drop made entirely by an anonymous browser (the tool uploads through
the public link anonymously, as the page does, but adds the `filedrop`
entry signed in as the owner, with the link token).

---

## 9. Phased implementation plan

### E0. Plan (this document)

### E1. `nc-e2ee` crypto primitives (offline) — done

`EncryptionHelper` complete (§3.1–3.3, 3.7), `E2eKeys`, word list,
certificate/key parsing, CSR, CMS sign/verify, Qt JSON writer. Port
`testclientsideencryption.cpp` (10). Proofs: OpenSSL CLI on the host
(`openssl cms -verify`, `openssl req -verify`, `openssl pkeyutl` OAEP
SHA-256) on what we produce; upstream test vectors.

Done: `crates/nc-e2ee` (helper, gcm, keys, cms, qjson, wordlist); the 8
upstream functions ported, OpenSSL interop in both directions
(`tests/openssl_interop.rs`). The `E2eKeys` holder landed with E2
(`metadata.rs`).

### E2. `FolderMetadata` (offline) — done

All versions (§3.4–3.5), users, filedrop, signature, counter, key
checksums, name validation. Port `testclientsideencryptionv2.cpp` (10) and
`testsecurefiledrop.cpp` (2). Proof: the format oracle (§8.2-1) reads our
v1.2 and v2.1 metadata and files, and we read its output.

Done: `crates/nc-e2ee/src/metadata.rs`; the 7 + 2 upstream functions
ported, all their `QEXPECT_FAIL` checks asserted. Format oracle:
`tools/e2ee/build-format-oracle.sh` (e2ee-oracle.cpp linked like
ClientSideEncryptionV2Test) and `tools/e2ee/run-format-oracle.sh` against
`crates/nc-e2ee/examples/format_peer.rs`. Result on 2026-12-13, 16 checks,
0 failures: upstream reads our 1.2 and 2.0 metadata and decrypts our files
(100 kB, small, empty, plus a folder entry), we read and decrypt upstream's
1.2 and 2.0, a 2.0 folder shared to a second key pair is read by that user
in both directions, a third user cannot read it, and the 2.0 documents
have the same keys in the same order. Upstream cannot read its own 1.2
output (D12, confirmed); we read it.

### E3. Account keys on a real server — done

OCS jobs (§3.6) in `nc-dav`, capability fixes, `ClientSideEncryption`
init in `nc-daemon` (keychain, server, generation, mnemonic), `ncsync e2ee`
subcommands, control requests. Proof: matrix rows 1–2 on the docker stack.

Done: `nc_dav::e2ee_jobs` (every call of §3.6, the `e2e-token` placement
copied from the jobs: query on v1, header on v2), the capability rules
(`enabled=false` → 0.0, minor version required, `NCRS_E2EE_API_VERSION`
override), `nc_e2ee::account` (private key for the server, the three
derivations, `checkEncryptionIsWorking`), `nc_daemon::e2ee`
(`initialize_from_server`: fetch or generate; `E2eeVault`: keyring items
`<user>_e2e-private|certificate|mnemonic:<url>/:<id>` of service `ncsyncd`,
or 0600 files in the state directory, plus a read-only systemd credential
`<credential>-e2e-mnemonic`), `ncsync e2ee status|setup|show-mnemonic|forget`.
Not done in E3: control requests to a running daemon (the daemon does not
use the keys before E4), the takeover of the official client's E2EE
keychain items (E6).

Proof (`tools/e2ee/run-keys-interop.sh`, 2026-12-13, NC 34.0.7 +
end_to_end_encryption 2.6.0): the official `ClientSideEncryption`
(`e2ee-oracle server-init`: `getPublicKeyFromServer` with a gnome-keyring
in its container and its passphrase dialog answered) generated a user's
keys and `ncsync e2ee setup --mnemonic-file` read them (same certificate);
`ncsync e2ee setup --generate` created another user's keys (CSR signed by
the server, private key stored) and the official client read them with the
printed mnemonic, including its `checkEncryptionIsWorking`. The server app
refuses clients whose User-Agent is not a Nextcloud client's (403); ours
(`mirall/…`) passes.

### E4. Engine read path — done

Discovery metadata fetch, mangled names, nested folders (root lookup),
download + decrypt, unblacklisting when E2EE becomes ready, `--e2ee-…` for
`ncsync sync`; FakeServer E2EE endpoints; build `nextcloudcmd-e2ee`. Proof:
matrix row 4 (read side).

Starting points left by E3: the account needs `Account::e2e()` (an
`Option<Arc<E2eKeys>>` the daemon fills from `E2eeVault::load` at start
and after `ncsync e2ee setup`, with `keys_still_on_server` as upstream's
`checkServerHasSavedKeys`), then `nc_e2ee::metadata::E2eContext` is built
from it. The engine oracle can reuse `e2ee-oracle server-init` (it already
sets up an upstream `Account` with real keys against the server): patching
nextcloudcmd the way `nextcloudcmd-vfs.patch` does, call
`account->e2e()->getPublicKeyFromServer()` with the same dialog answer
before the sync starts, with a gnome-keyring in the container
(`dbus-run-session`, as `run-keys-interop.sh` does).

Done: `Account::e2e()` (keys loaded by the daemon from `E2eeVault` at
start, fetched from the server by `ncsync sync --e2ee-mnemonic-file`);
discovery fetches the metadata of an encrypted directory after its
PROPFIND (`nc_sync::e2ee`: `EncryptedFolderMetadataHandler`, the root
lookup of nested folders), maps mangled names, sets the directory's
encryption status, keeps the mangled server path; the blacklist applies
only without keys, and `E2eFoldersToRemoveFromBlacklist` is applied when a
folder is added with keys (`slotPossiblyUnblacklistE2EeFoldersAndRestartSync`);
downloads under an encrypted parent fetch the parent metadata, GET the
mangled path and decrypt (`PropagateDownloadEncrypted`); the VFS
placeholder size rules (tag size) are ported. Safety until E5: any job
that would change the server inside an encrypted tree (upload, mkdir,
delete, move into or out of it) becomes an error item
(`E2EE_READ_ONLY_ERROR`) in `OwncloudPropagator::createJob`.

Deviations, both on the safe side: a metadata request that fails with
anything but 404 leaves the directory alone (upstream goes on with the
mangled names, which makes the real files look deleted on the server: the
official engine removed a user's local files this way when the test
server answered 502); a downloaded file whose GCM tag does not verify is
not moved into place (upstream ignores the result of `fileDecryption`),
and a completely resumed encrypted download is decrypted (upstream skips
`finalizeDownload` then).

Proof (`tools/e2ee/run-engine-interop.sh`, 2026-12-13, NC 34.0.7 +
end_to_end_encryption 2.6.0, metadata 2.x): the official engine
(`nextcloudcmd-e2ee`) encrypted a folder with `EncryptFolderJob` and
uploaded files, two nested folders, a 12 MB file and a non-ASCII name;
the server only listed mangled names; `ncsync sync --e2ee-mnemonic-file`
produced the identical tree (names and bytes), a second run changed
nothing, and it followed the official client's edit, delete, rename and
new file. ncsync's own changes inside the folder (new file, edit, delete)
failed with the read-only error and the official client saw none of them
on the server; without keys the folder was skipped. The 1.2 variant of
row 4 cannot be produced by the official engine against this server app
(its v1 lock of a folder without metadata answers 500 to
`EncryptFolderJob`); reading 1.2 metadata written by the official code is
covered by the format oracle (E2). FakeServer tests:
`nc-testutils/tests/rust_only_e2ee.rs`.

### E5. Engine write path — done (migration and file drop moved to E6)

Upload (lock kept, token header, unlock, rollback), mkdir, delete (file,
folder, top-level), E2EE moves, `EncryptFolderJob`, stale lock recovery,
`UPDATE_ENCRYPTION_METADATA` (1.x → 2.x migration, file drop). Proof:
matrix rows 3–6, 8.

Done: `nc_sync::e2ee::MetadataHandler` (the write side of
`EncryptedFolderMetadataHandler`: lock with the next counter, POST the
first metadata and PUT the next ones with the token and the signature,
unlock), `lock_encrypt_folder`/`unlock_encrypt_folder` with the
`e2EeLockedFolders` bookkeeping, `encrypt_folder` (`EncryptFolderJob`);
in the propagator (`propagator/encrypted.rs`) `PropagateUploadEncrypted`
(v1 and chunked uploads, the `e2e-token` header), the encrypted
`PropagateRemoteMkdir` (MKCOL under the parent lock, then
`EncryptFolderJob` for the new folder), `PropagateRemoteDeleteEncrypted`
and `…RootFolder`; moves stay the removal + upload of discovery
(`isE2eeMove`), and a server MOVE touching an encrypted tree is refused
(never produced). The sync start lifts the locks left in the journal
(`SyncEngine::startSync`). `ncsync sync --e2ee-encrypt PATH` is the
settings' "Encrypt" (`canEncryptOrDecrypt` checks: synced, keys, empty).
The read-only guard of E4 is gone.

Deviations, on the safe side: every exit of an encrypted upload unlocks
the folder (upstream unlocks on some failures only and leaves the others
to the lock timeout); a stored lock token is decoded before the unlock
(D9; upstream's unlock with the base64 text is refused, so its recovery
never works) and an unreadable one is dropped (upstream then never starts
the sync); a failed metadata setup unlocks before reporting. The MIME type
of a new file comes from its extension (`mime_guess`), upstream's
`QMimeDatabase` also sniffs the content; the type is only informative.
`UpdateE2eeFolderMetadataJob` / `UpdateMigratedE2eeMetadataJob`
(`UPDATE_ENCRYPTION_METADATA`) moved to E6.

Proof (`tools/e2ee/run-engine-interop.sh`, 2026-12-14, NC 34.0.7 +
end_to_end_encryption 2.6.0, metadata 2.x, 23 checks, 0 failure): after
the E4 read checks, ncsync changed the official client's folder (new
file, edit, delete, rename, removal of a nested folder, a new nested
folder with a non-ASCII file, a 25 MB chunked upload): the server listed
only mangled names and the official engine produced the identical tree.
ncsync encrypted an empty folder of its own (`--e2ee-encrypt`; the server
flags it), filled it, the official engine read it, then ncsync followed
the official client's edit, new file and delete there. ncsync killed
during an upload left its token in the journal; the next run lifted the
lock and uploaded, the official engine read the result. ncsync deleted its
top-level encrypted folder (gone for the server and the official client);
both trees identical at the end. Windows (VM, `ncsync.exe` built for
x86_64-pc-windows-gnu, same server): a fresh sync read the whole tree
both clients wrote (76 files, names and SHA-256 identical to the official
engine's tree), then its new file, edit, delete, nested folder rename and
new folder with a 3 MB file were read identically by the official engine.
FakeServer: `rust_only_local_changes_in_encrypted_folder_are_uploaded_encrypted`
(token on every write and metadata upload, growing counters, all locks
released, uploads decrypt with the stored metadata).

### E6. Migration, file drop, sharing and GUI — done

`UpdateE2eeFolderUsersMetadataJob`, share dialog, E2EE panel, mnemonic
dialogs, "Encrypt" action, "Forget"; takeover/handback of the E2EE keychain
entries. Proof: matrix rows 6–8 (row 5 cannot run on a 2.x server, §8.3); GUI bench (`tools/guitest`).

Done: `nc_sync::e2ee::update_folder_users_metadata`
(`UpdateE2eeFolderUsersMetadataJob`: Add, Remove, ReEncrypt; the user's
certificate fetched from the server when not given; the nested folders
re-encrypted with the new metadata key under the top-level lock, then
one unlock); in the propagator the `UPDATE_ENCRYPTION_METADATA` dispatch
of `PropagateDirectory` (`UpdateE2eeFolderMetadataJob` for a file drop or
a 1.x folder below API 2.0, `UpdateMigratedE2eeMetadataJob` per
top-level folder from API 2.0, which adds the account's own certificate
and re-encrypts the nested folders), and the sync start schedules every
encrypted folder whose stored status is below the server's for remote
discovery (`listAllE2eeFoldersWithEncryptionStatusLessThan`), without
which the migration never starts. The daemon answers `e2ee-status`,
`e2ee-setup` (new keys or the mnemonic; the keys go to the running
account, the encrypted folders leave the blacklist and sync),
`e2ee-mnemonic`, `e2ee-forget` (`removeLocalE2eFiles`: the top-most
encrypted folders go to the blacklist and to
`E2eFoldersToRemoveFromBlacklist`), `encrypt-folder` and
`e2ee-folder-user`. The GUI has the account's encryption section (set
up, enter the mnemonic of another device, display, forget with the
upstream warning), the mnemonic dialog (selectable monospace block, copy,
"I wrote the 12 words down" before closing after a generation), "Encrypt
a folder…" in the folder menu, and the share dialog of an encrypted
top-level folder with 2.x metadata creates and deletes user shares after
the metadata step (`createE2EeShareJob`, `slotDeleteE2EeShare`); links
stay unavailable there, as upstream offers no secure file drop link from
the desktop. `ncsync sync --e2ee-share PATH=USER` / `--e2ee-unshare` are
the command-line form. The takeover copies the official client's
`_e2e-private`, `_e2e-certificate` and `_e2e-mnemonic` QtKeychain items
(read only, checked to match) when ours has no keys; the hand-back has
nothing to undo.

Deviations: the entered mnemonic is lower-cased with single spaces
before it is stored (upstream stores it as typed while the v1 metadata
checksums use it as stored, so a mistyped case would make a 1.x folder
unreadable to the other devices); "Encrypt a folder…" lists the first
level of the synced folder (upstream has a context menu on any folder in
the folder tree).

Proof (2026-12-14, NC 34.0.7 + end_to_end_encryption 2.6.0): the
engine interop rows 6–8 of §8.3 and the GUI walk, all green in
`tools/itest/run-e2ee.sh`; FakeServer tests
`rust_only_folder_users_are_added_and_removed`,
`rust_only_file_drop_is_moved_into_the_folder`,
`rust_only_metadata_1_2_is_migrated_to_2`; unit tests of the share model
(`e2ee_top_level_folder_share_updates_the_metadata_first`) and of the
keychain import (`official_keychain_items_are_imported`). Two things the
real server taught: a file drop must not take the folder lock (an aborted
lock left its counter behind and every later lock got 412; the server's
own file drop page uploads through a public link instead), and the
migration only starts because the sync start re-schedules the folders
whose stored encryption status is behind the server's.

### E7. Acceptance — done

The full matrix (§8.3) scripted in `tools/itest/run-e2ee.sh` (format
oracle, keys interop, engine interop, GUI walk), docs, CHANGELOG,
test-parity tables. Status per row in §8.3; rows 5 (server refuses the
v1 API), web and mobile are not provable here.

### LATER

- PKCS#11 hardware tokens (D1), certificate migration.
- Metadata 2.1 specifics beyond the version string (upstream v34 writes
  2.1 with the 2.0 layout; follow upstream when it changes).
- macOS File Provider E2EE (upstream does not support it either).

---

## 10. Decisions

- **D1 — Software keys only.** PKCS#11 tokens (`libp11`,
  `ClientSideEncryptionTokenSelector`, `enforceUseHardwareTokenEncryption`)
  are out: an account that the server forces to use a token is reported as
  "E2EE with a hardware token is not supported" and its encrypted folders
  stay blacklisted.
- **D2 — RSA on aws-lc-rs.** §5.
- **D3 — AES-GCM on RustCrypto, streaming GCM ported.** §5. The streaming
  code is the one piece of hand-written cryptography; it is checked against
  aes-gcm for every length and against upstream on real files.
- **D4 — PBKDF2/gzip/word list.** §5.
- **D5 — CMS built and checked by us over the `cms` types.** The
  SignedData we produce has the shape of OpenSSL's `CMS_sign` default
  (version 1, SHA-256 digest algorithm, `id-data` detached content, the
  signer certificate in `certificates`, `issuerAndSerialNumber`, signed
  attributes content-type, signing-time, message-digest, RSA PKCS#1 v1.5
  with SHA-256). Verification follows `CMS_verify` with
  `CMS_NO_SIGNER_CERT_VERIFY`: message-digest attribute = digest of the
  content, signature over the DER `SET OF` attributes with the signer
  certificate's key, then the signer must match one of the folder users'
  certificates by issuer and serial. Accepted digest algorithms: SHA-256,
  SHA-384, SHA-512, SHA-1 (what OpenSSL accepts); signatures RSA PKCS#1
  v1.5 and RSA-PSS (Android's BouncyCastle may use either; checked in E7).
- **D6 — Qt JSON writer.** Needed for the signature (re-serialised JSON
  must be byte-identical across clients) and used for every JSON we upload,
  so our metadata is byte-shaped like upstream's.
- **D7 — Versions.** Read 1.0–2.1, write the capability version (1.2 or
  2.x) exactly like upstream, including `"version": "2.1"` with the 2.0
  layout on today's servers.
- **D8 — Server key check.** Real check, warning only (§3.8).
- **D9 — Stale lock token.** Decoded before the unlock (§3.8).
- **D10 — Keychain names identical to upstream**, so a takeover keeps E2EE
  and a handback leaves the official client set up.
- **D12 — 1.2 `metadataKey` written readable.** Upstream 34.0.5 writes
  `base64(base64(RSA(key)))` but reads RSA, then three base64 decodes,
  i.e. it expects `base64(RSA(base64(base64(key))))`, which is what the
  older clients wrote. We write the readable form and read both. The
  format oracle confirmed it: upstream 34.0.5 does not read its own 1.2
  metadata, reads ours.
- **D11 — Headless servers.** `ncsyncd` reads the mnemonic from the
  keychain or a systemd credential; it never generates keys (generation
  needs a human to write the mnemonic down).

---

## 11. Risks

- **Silent format divergence** (highest): mitigated by the two oracles
  (§8.2) and the matrix (§8.3), run before any release that writes E2EE.
- **Signature canonicalisation** across Qt, Android (Java JSON) and iOS:
  if another client signs a different serialisation, upstream fails the
  same way we do; we match Qt, which is the reference the server app's
  tests use.
- **`cms` 0.3 is a release candidate**: only its ASN.1 types are used, and
  the DER we emit is checked by OpenSSL (`openssl cms -verify`) and the
  upstream oracle; pin the exact version.
- **QtKeychain binary entries**: if the backend encoding differs from what
  we expect, a takeover would ask for the mnemonic again (no data risk).
- **Lock contention**: a crash between lock and unlock leaves the folder
  locked for other clients until the server timeout; D9 makes our recovery
  work, upstream's does not.
- **Counter**: upstream never checks that the counter grows (TODO in
  `foldermetadata.cpp`); we do not either, to stay ISO; noted for later.
- **Data loss on decrypt failure**: a download whose tag does not verify
  must never replace the local file; the temp-file path of the download job
  already guarantees that, and a test covers it.
