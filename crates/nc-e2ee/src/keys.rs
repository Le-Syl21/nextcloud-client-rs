// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Keys and certificates: what upstream keeps in `CertificateInformation`
//! and handles with OpenSSL `PKey`/`X509`/`QSslCertificate`.
//!
//! RSA is done by aws-lc-rs (OAEP with SHA-256 and MGF1-SHA-256 for
//! software keys, `RSA_PKCS1_OAEP_PADDING` + `EVP_sha256()` upstream;
//! PKCS#1 v1.5 SHA-256 signatures for the CSR and the CMS). Parsing and
//! encoding of certificates and CSRs uses RustCrypto `x509-cert`/`der`.

use std::str::FromStr;

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{
    KeySize, OAEP_SHA256_MGF1SHA256, OaepPrivateDecryptingKey, OaepPublicEncryptingKey,
    PrivateDecryptingKey, PublicEncryptingKey,
};
use aws_lc_rs::signature::{self, RsaKeyPair};
use der::asn1::{
    Any, BitString, Null, ObjectIdentifier, OctetString, PrintableStringRef, Utf8StringRef,
};
use der::{Decode, Encode};
use log::{info, warn};
use sha2::{Digest, Sha256};
use spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};
use x509_cert::Certificate as X509;
use x509_cert::attr::AttributeTypeAndValue;
use x509_cert::name::{Name, RdnSequence, RelativeDistinguishedName};
use x509_cert::request::{CertReq, CertReqInfo, Version};
use zeroize::Zeroizing;

use crate::helper::{b64, from_b64};

const LOG: &str = "nextcloud.sync.clientsideencryption";

pub(crate) const OID_RSA_ENCRYPTION: &str = "1.2.840.113549.1.1.1";
pub(crate) const OID_SHA256_WITH_RSA: &str = "1.2.840.113549.1.1.11";

/// Errors of key and certificate handling.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    /// The input is not a PEM block of the expected kind.
    #[error("invalid PEM: {0}")]
    Pem(&'static str),
    /// DER decoding or encoding failed.
    #[error("invalid DER: {0}")]
    Der(#[from] der::Error),
    /// aws-lc-rs refused the key.
    #[error("invalid key: {0}")]
    Key(String),
    /// An RSA operation failed.
    #[error("RSA operation failed")]
    Rsa,
}

/// One PEM block: its label and DER bytes.
pub fn pem_decode(data: &[u8]) -> Option<(String, Vec<u8>)> {
    let text = String::from_utf8_lossy(data);
    let begin = text.find("-----BEGIN ")?;
    let rest = &text[begin + 11..];
    let label_end = rest.find("-----")?;
    let label = rest[..label_end].to_owned();
    let body = &rest[label_end + 5..];
    let end = body.find("-----END ")?;
    Some((label, from_b64(&body.as_bytes()[..end])))
}

/// All PEM blocks of `data` with the given label.
pub fn pem_decode_all(data: &[u8], wanted: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = data;
    while let Some((label, der)) = pem_decode(rest) {
        if label == wanted {
            out.push(der);
        }
        let text = String::from_utf8_lossy(rest);
        let Some(pos) = text.find("-----END ") else {
            break;
        };
        let after = &text[pos + 9..];
        let Some(close) = after.find("-----") else {
            break;
        };
        let consumed = text.len() - after.len() + close + 5;
        rest = &rest[consumed.min(rest.len())..];
    }
    out
}

/// PEM like OpenSSL's `PEM_write_bio_*` and `QSslCertificate::toPem()`:
/// 64-character lines, LF, trailing newline.
pub fn pem_encode(label: &str, der: &[u8]) -> String {
    let body = b64(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in body.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// An RSA private key (PKCS#8 DER), wiped from memory on drop.
#[derive(Clone)]
pub struct PrivateKey {
    pkcs8: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivateKey(..)")
    }
}

impl PrivateKey {
    /// A new RSA-2048 key (`generateKeyPair`).
    pub fn generate() -> Result<Self, KeyError> {
        let key = PrivateDecryptingKey::generate(KeySize::Rsa2048)
            .map_err(|e| KeyError::Key(e.to_string()))?;
        let der = key.as_der().map_err(|e| KeyError::Key(e.to_string()))?;
        Ok(Self {
            pkcs8: Zeroizing::new(der.as_ref().to_vec()),
        })
    }

    /// From PEM (`PRIVATE KEY` or `RSA PRIVATE KEY`), or from raw DER
    /// (PKCS#8 or PKCS#1), which some clients store after base64 decoding.
    pub fn from_pem(data: &[u8]) -> Result<Self, KeyError> {
        let der = match pem_decode(data) {
            Some((label, der)) if label == "PRIVATE KEY" => der,
            Some((label, der)) if label == "RSA PRIVATE KEY" => wrap_pkcs1(&der)?,
            Some(_) => return Err(KeyError::Pem("not a private key")),
            None => {
                if PrivateDecryptingKey::from_pkcs8(data).is_ok() {
                    data.to_vec()
                } else {
                    wrap_pkcs1(data)?
                }
            }
        };
        PrivateDecryptingKey::from_pkcs8(&der).map_err(|e| KeyError::Key(e.to_string()))?;
        Ok(Self {
            pkcs8: Zeroizing::new(der),
        })
    }

    /// `PEM_write_bio_PrivateKey` / `privateKeyToPem`: PKCS#8 PEM.
    pub fn to_pem(&self) -> Zeroizing<String> {
        Zeroizing::new(pem_encode("PRIVATE KEY", &self.pkcs8))
    }

    /// The PKCS#8 DER bytes.
    pub fn pkcs8_der(&self) -> &[u8] {
        &self.pkcs8
    }

    /// SubjectPublicKeyInfo DER of the public half.
    pub fn public_key_der(&self) -> Result<Vec<u8>, KeyError> {
        let key = self.decrypting_key()?;
        let der = key
            .public_key()
            .as_der()
            .map_err(|e| KeyError::Key(e.to_string()))?;
        Ok(der.as_ref().to_vec())
    }

    /// `PEM_write_bio_PUBKEY`: the `_e2e-public` keychain entry.
    pub fn public_key_pem(&self) -> Result<String, KeyError> {
        Ok(pem_encode("PUBLIC KEY", &self.public_key_der()?))
    }

    fn decrypting_key(&self) -> Result<PrivateDecryptingKey, KeyError> {
        PrivateDecryptingKey::from_pkcs8(&self.pkcs8).map_err(|e| KeyError::Key(e.to_string()))
    }

    /// RSA-OAEP (SHA-256, MGF1-SHA-256) decryption.
    pub fn decrypt_oaep(&self, ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>, KeyError> {
        let key =
            OaepPrivateDecryptingKey::new(self.decrypting_key()?).map_err(|_| KeyError::Rsa)?;
        let mut out = Zeroizing::new(vec![0u8; key.min_output_size()]);
        let n = key
            .decrypt(&OAEP_SHA256_MGF1SHA256, ciphertext, &mut out, None)
            .map_err(|_| KeyError::Rsa)?
            .len();
        out.truncate(n);
        Ok(out)
    }

    /// RSA PKCS#1 v1.5 signature with SHA-256 (`X509_REQ_sign`, `CMS_sign`).
    pub fn sign_sha256(&self, message: &[u8]) -> Result<Vec<u8>, KeyError> {
        let pair = RsaKeyPair::from_pkcs8(&self.pkcs8).map_err(|e| KeyError::Key(e.to_string()))?;
        let mut sig = vec![0u8; pair.public_modulus_len()];
        pair.sign(
            &signature::RSA_PKCS1_SHA256,
            &aws_lc_rs::rand::SystemRandom::new(),
            message,
            &mut sig,
        )
        .map_err(|_| KeyError::Rsa)?;
        Ok(sig)
    }

    /// The same key as the certificate's (`X509_check_private_key`).
    pub fn matches(&self, certificate: &Certificate) -> bool {
        self.public_key_der().ok().as_deref() == Some(certificate.spki_der())
    }

    /// `generateCSR`: PEM certificate signing request, subject
    /// `C=DE, ST=Baden-Wuerttemberg, L=Stuttgart, O=Nextcloud, CN=<user>`,
    /// signed with SHA-256.
    pub fn certificate_signing_request(&self, common_name: &str) -> Result<String, KeyError> {
        let spki = SubjectPublicKeyInfoOwned::from_der(&self.public_key_der()?)?;
        let mut seq = RdnSequence::default();
        let entries: [(&str, &str, bool); 5] = [
            ("2.5.4.6", "DE", true),
            ("2.5.4.8", "Baden-Wuerttemberg", false),
            ("2.5.4.7", "Stuttgart", false),
            ("2.5.4.10", "Nextcloud", false),
            ("2.5.4.3", common_name, false),
        ];
        for (oid, value, printable) in entries {
            let value = if printable {
                Any::encode_from(&PrintableStringRef::new(value)?)?
            } else {
                Any::encode_from(&Utf8StringRef::new(value)?)?
            };
            let mut rdn = RelativeDistinguishedName::default();
            rdn.insert(AttributeTypeAndValue {
                oid: ObjectIdentifier::new_unwrap(oid),
                value,
            })?;
            seq.push(rdn);
        }
        let info = CertReqInfo {
            version: Version::V1,
            subject: Name::hazmat_from_rdn_sequence(seq),
            public_key: spki,
            attributes: Default::default(),
        };
        let signature = self.sign_sha256(&info.to_der()?)?;
        let req = CertReq {
            info,
            algorithm: AlgorithmIdentifierOwned {
                oid: ObjectIdentifier::new_unwrap(OID_SHA256_WITH_RSA),
                parameters: Some(Any::encode_from(&Null)?),
            },
            signature: BitString::from_bytes(&signature)?,
        };
        Ok(pem_encode("CERTIFICATE REQUEST", &req.to_der()?))
    }
}

/// PKCS#1 `RSAPrivateKey` DER wrapped into a PKCS#8 `PrivateKeyInfo`.
fn wrap_pkcs1(pkcs1: &[u8]) -> Result<Vec<u8>, KeyError> {
    #[derive(der::Sequence)]
    struct PrivateKeyInfo {
        version: u8,
        algorithm: AlgorithmIdentifierOwned,
        private_key: OctetString,
    }
    let info = PrivateKeyInfo {
        version: 0,
        algorithm: AlgorithmIdentifierOwned {
            oid: ObjectIdentifier::new_unwrap(OID_RSA_ENCRYPTION),
            parameters: Some(Any::encode_from(&Null)?),
        },
        private_key: OctetString::new(pkcs1)?,
    };
    Ok(info.to_der()?)
}

/// An X.509 certificate (`QSslCertificate`).
#[derive(Clone, Debug)]
pub struct Certificate {
    der: Vec<u8>,
    parsed: X509,
    spki: Vec<u8>,
}

impl PartialEq for Certificate {
    fn eq(&self, other: &Self) -> bool {
        self.der == other.der
    }
}

impl Certificate {
    /// The first `CERTIFICATE` block of `data`.
    pub fn from_pem(data: &[u8]) -> Result<Self, KeyError> {
        match pem_decode(data) {
            Some((label, der)) if label == "CERTIFICATE" => Self::from_der(&der),
            _ => Err(KeyError::Pem("not a certificate")),
        }
    }

    /// From DER.
    pub fn from_der(der: &[u8]) -> Result<Self, KeyError> {
        let parsed = X509::from_der(der)?;
        let spki = parsed
            .tbs_certificate()
            .subject_public_key_info()
            .to_der()?;
        Ok(Self {
            der: der.to_vec(),
            parsed,
            spki,
        })
    }

    /// `QSslCertificate::toPem()`.
    pub fn to_pem(&self) -> String {
        pem_encode("CERTIFICATE", &self.der)
    }

    /// DER bytes.
    pub fn der(&self) -> &[u8] {
        &self.der
    }

    /// The parsed certificate.
    pub fn x509(&self) -> &X509 {
        &self.parsed
    }

    /// SubjectPublicKeyInfo DER.
    pub fn spki_der(&self) -> &[u8] {
        &self.spki
    }

    /// `sha256Fingerprint()`: `digest(Sha256).toBase64()`.
    pub fn sha256_fingerprint(&self) -> String {
        b64(&Sha256::digest(&self.der))
    }

    /// The subject's common name, if any.
    pub fn common_name(&self) -> Option<String> {
        let cn = self
            .parsed
            .tbs_certificate()
            .subject()
            .common_name()
            .ok()??;
        Some(cn.value().into_owned())
    }

    /// RSA-OAEP (SHA-256, MGF1-SHA-256) encryption with the certificate's key.
    pub fn encrypt_oaep(&self, data: &[u8]) -> Result<Vec<u8>, KeyError> {
        let key =
            PublicEncryptingKey::from_der(&self.spki).map_err(|e| KeyError::Key(e.to_string()))?;
        let key = OaepPublicEncryptingKey::new(key).map_err(|_| KeyError::Rsa)?;
        let mut out = vec![0u8; key.ciphertext_size()];
        let n = key
            .encrypt(&OAEP_SHA256_MGF1SHA256, data, &mut out, None)
            .map_err(|_| KeyError::Rsa)?
            .len();
        out.truncate(n);
        Ok(out)
    }

    /// The certificate is signed by `issuer_public_key_pem` (a PEM public
    /// key or certificate): the check `checkServerPublicKeyValidity` meant
    /// to make (upstream's always passes, docs/e2ee-plan.md §3.8).
    pub fn is_signed_by(&self, issuer_public_key_pem: &[u8]) -> bool {
        let spki = match pem_decode(issuer_public_key_pem) {
            Some((label, der)) if label == "PUBLIC KEY" => der,
            Some((label, der)) if label == "CERTIFICATE" => match Self::from_der(&der) {
                Ok(c) => c.spki,
                Err(_) => return false,
            },
            _ => return false,
        };
        let Ok(tbs) = self.parsed.tbs_certificate().to_der() else {
            return false;
        };
        let Some(sig) = self.parsed.signature().as_bytes() else {
            return false;
        };
        verify_rsa(
            self.parsed.signature_algorithm().oid.to_string().as_str(),
            &spki,
            &tbs,
            sig,
        )
    }
}

/// Verifies an RSA signature given the signature algorithm OID (with an
/// implied digest) and the signer's SubjectPublicKeyInfo DER.
pub(crate) fn verify_rsa(sig_oid: &str, spki_der: &[u8], message: &[u8], sig: &[u8]) -> bool {
    let alg: &dyn signature::VerificationAlgorithm = match sig_oid {
        OID_SHA256_WITH_RSA => &signature::RSA_PKCS1_2048_8192_SHA256,
        "1.2.840.113549.1.1.12" => &signature::RSA_PKCS1_2048_8192_SHA384,
        "1.2.840.113549.1.1.13" => &signature::RSA_PKCS1_2048_8192_SHA512,
        "1.2.840.113549.1.1.5" => &signature::RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY,
        other => {
            warn!(target: LOG, "unsupported signature algorithm {other}");
            return false;
        }
    };
    rsa_public_key(spki_der).is_some_and(|key| {
        signature::UnparsedPublicKey::new(alg, key)
            .verify(message, sig)
            .is_ok()
    })
}

/// The PKCS#1 `RSAPublicKey` inside a SubjectPublicKeyInfo, the form
/// aws-lc-rs verification takes.
pub(crate) fn rsa_public_key(spki_der: &[u8]) -> Option<Vec<u8>> {
    let spki = SubjectPublicKeyInfoOwned::from_der(spki_der).ok()?;
    if spki.algorithm.oid != ObjectIdentifier::new_unwrap(OID_RSA_ENCRYPTION) {
        info!(target: LOG, "not an RSA key");
        return None;
    }
    spki.subject_public_key.as_bytes().map(<[u8]>::to_vec)
}

/// `encryptStringAsymmetric(certificate, data)`: base64 of the RSA-OAEP
/// ciphertext, `None` on failure.
pub fn encrypt_string_asymmetric(certificate: &Certificate, data: &[u8]) -> Option<String> {
    match certificate.encrypt_oaep(data) {
        Ok(ct) => Some(b64(&ct)),
        Err(e) => {
            warn!(target: LOG, "encrypt failed: {e}");
            None
        }
    }
}

/// `decryptStringAsymmetric(key, base64Data)`: **base64** of the
/// plaintext (callers decode it), `None` on failure.
pub fn decrypt_string_asymmetric(
    key: &PrivateKey,
    base64_data: &[u8],
) -> Option<Zeroizing<String>> {
    match key.decrypt_oaep(&from_b64(base64_data)) {
        Ok(plain) => Some(Zeroizing::new(b64(&plain))),
        Err(e) => {
            warn!(target: LOG, "Could not decrypt the data. {e}");
            None
        }
    }
}

/// `ObjectIdentifier` from text (compile-time constants above).
pub(crate) fn oid(s: &str) -> ObjectIdentifier {
    ObjectIdentifier::from_str(s).expect("valid OID constant")
}

#[cfg(test)]
pub(crate) mod tests;
