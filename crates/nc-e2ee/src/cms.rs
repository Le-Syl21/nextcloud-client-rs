// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The CMS signature of the v2 metadata
//! (`generateSignatureCryptographicMessageSyntax`,
//! `verifySignatureCryptographicMessageSyntax`).
//!
//! Upstream calls OpenSSL `CMS_sign(cert, key, NULL, data, CMS_DETACHED)`
//! and `CMS_verify(cms, NULL, NULL, data, NULL, CMS_DETACHED |
//! CMS_NO_SIGNER_CERT_VERIFY)` followed by `CMS_SignerInfo_cert_cmp`
//! against the folder users' certificates. This builds the same SignedData
//! shape (SHA-256, detached `id-data`, the signer certificate included,
//! `issuerAndSerialNumber`, signed attributes content-type, signing-time and
//! message-digest, RSA PKCS#1 v1.5) with the RustCrypto `cms` types, and
//! checks one the way `CMS_verify` does (docs/e2ee-plan.md D5).

use cms::cert::{CertificateChoices, IssuerAndSerialNumber};
use cms::content_info::{CmsVersion, ContentInfo};
use cms::signed_data::{
    CertificateSet, EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo, SignerInfos,
};
use der::asn1::{Any, ObjectIdentifier, OctetString, SetOfVec, UtcTime};
use der::{Decode, Encode};
use log::{debug, warn};
use sha2::Digest;
use spki::AlgorithmIdentifierOwned;
use x509_cert::attr::Attribute;
use x509_cert::ext::pkix::SubjectKeyIdentifier;

use crate::keys::{Certificate, OID_RSA_ENCRYPTION, PrivateKey, oid, verify_rsa};

const LOG: &str = "nextcloud.sync.clientsideencryption";

const OID_SIGNED_DATA: &str = "1.2.840.113549.1.7.2";
const OID_DATA: &str = "1.2.840.113549.1.7.1";
const OID_CONTENT_TYPE: &str = "1.2.840.113549.1.9.3";
const OID_MESSAGE_DIGEST: &str = "1.2.840.113549.1.9.4";
const OID_SIGNING_TIME: &str = "1.2.840.113549.1.9.5";
const OID_SHA1: &str = "1.3.14.3.2.26";
const OID_SHA256: &str = "2.16.840.1.101.3.4.2.1";
const OID_SHA384: &str = "2.16.840.1.101.3.4.2.2";
const OID_SHA512: &str = "2.16.840.1.101.3.4.2.3";

fn alg(oid_str: &str) -> AlgorithmIdentifierOwned {
    AlgorithmIdentifierOwned {
        oid: oid(oid_str),
        parameters: None,
    }
}

fn attribute(oid_str: &str, value: Any) -> Result<Attribute, der::Error> {
    let mut values = SetOfVec::new();
    values.insert(value)?;
    Ok(Attribute {
        oid: oid(oid_str),
        values,
    })
}

/// Detached CMS SignedData (DER) of `data` by `certificate`/`key`.
pub fn sign(certificate: &Certificate, key: &PrivateKey, data: &[u8]) -> Option<Vec<u8>> {
    let r = (|| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let digest = sha2::Sha256::digest(data);
        let now = UtcTime::from_system_time(std::time::SystemTime::now())?;
        let mut attrs = SetOfVec::new();
        attrs.insert(attribute(
            OID_CONTENT_TYPE,
            Any::encode_from(&oid(OID_DATA))?,
        )?)?;
        attrs.insert(attribute(OID_SIGNING_TIME, Any::encode_from(&now)?)?)?;
        attrs.insert(attribute(
            OID_MESSAGE_DIGEST,
            Any::encode_from(&OctetString::new(digest.as_slice())?)?,
        )?)?;
        let signature = key.sign_sha256(&attrs.to_der()?)?;
        let tbs = certificate.x509().tbs_certificate();
        let signer = SignerInfo {
            version: CmsVersion::V1,
            sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                issuer: tbs.issuer().clone(),
                serial_number: tbs.serial_number().clone(),
            }),
            digest_alg: alg(OID_SHA256),
            signed_attrs: Some(attrs),
            signature_algorithm: AlgorithmIdentifierOwned {
                oid: oid(OID_RSA_ENCRYPTION),
                parameters: Some(Any::encode_from(&der::asn1::Null)?),
            },
            signature: OctetString::new(signature)?,
            unsigned_attrs: None,
        };
        let mut digest_algorithms = SetOfVec::new();
        digest_algorithms.insert(alg(OID_SHA256))?;
        let mut certs = SetOfVec::new();
        certs.insert(CertificateChoices::Certificate(certificate.x509().clone()))?;
        let mut signer_infos = SetOfVec::new();
        signer_infos.insert(signer)?;
        let signed = SignedData {
            version: CmsVersion::V1,
            digest_algorithms,
            encap_content_info: EncapsulatedContentInfo {
                econtent_type: oid(OID_DATA),
                econtent: None,
            },
            certificates: Some(CertificateSet(certs)),
            crls: None,
            signer_infos: SignerInfos(signer_infos),
        };
        let info = ContentInfo {
            content_type: oid(OID_SIGNED_DATA),
            content: Any::encode_from(&signed)?,
        };
        Ok(info.to_der()?)
    })();
    r.map_err(|e| warn!(target: LOG, "CMS signature failed: {e}"))
        .ok()
}

fn digest(oid_str: &str, data: &[u8]) -> Option<Vec<u8>> {
    Some(match oid_str {
        OID_SHA256 => sha2::Sha256::digest(data).to_vec(),
        OID_SHA384 => sha2::Sha384::digest(data).to_vec(),
        OID_SHA512 => sha2::Sha512::digest(data).to_vec(),
        OID_SHA1 => sha1::Sha1::digest(data).to_vec(),
        _ => return None,
    })
}

/// The signature algorithm OID implied by a SignerInfo: `rsaEncryption`
/// plus its digest algorithm, or an explicit `shaXWithRSAEncryption`.
fn rsa_signature_oid(signature_alg: &ObjectIdentifier, digest_alg: &str) -> Option<&'static str> {
    let s = signature_alg.to_string();
    if s == OID_RSA_ENCRYPTION {
        return Some(match digest_alg {
            OID_SHA256 => "1.2.840.113549.1.1.11",
            OID_SHA384 => "1.2.840.113549.1.1.12",
            OID_SHA512 => "1.2.840.113549.1.1.13",
            OID_SHA1 => "1.2.840.113549.1.1.5",
            _ => return None,
        });
    }
    [
        "1.2.840.113549.1.1.11",
        "1.2.840.113549.1.1.12",
        "1.2.840.113549.1.1.13",
        "1.2.840.113549.1.1.5",
    ]
    .into_iter()
    .find(|o| *o == s)
}

fn signer_matches(sid: &SignerIdentifier, cert: &Certificate) -> bool {
    let tbs = cert.x509().tbs_certificate();
    match sid {
        SignerIdentifier::IssuerAndSerialNumber(ias) => {
            &ias.issuer == tbs.issuer() && &ias.serial_number == tbs.serial_number()
        }
        SignerIdentifier::SubjectKeyIdentifier(ski) => matches!(
            tbs.get_extension::<SubjectKeyIdentifier>(),
            Ok(Some((_, ref own))) if own == ski
        ),
    }
}

/// `verifySignatureCryptographicMessageSyntax(cms, data, certificatePems)`:
/// the detached signature `cms_der` over `data` is valid with the signer
/// certificate it carries, and that signer is one of `certificate_pems`.
pub fn verify(cms_der: &[u8], data: &[u8], certificate_pems: &[&[u8]]) -> bool {
    let Ok(info) = ContentInfo::from_der(cms_der) else {
        debug!(target: LOG, "signature is not a CMS ContentInfo");
        return false;
    };
    if info.content_type != oid(OID_SIGNED_DATA) {
        return false;
    }
    let Ok(signed) = info.content.decode_as::<SignedData>() else {
        return false;
    };
    let embedded: Vec<Certificate> = signed
        .certificates
        .iter()
        .flat_map(|set| set.0.iter())
        .filter_map(|c| match c {
            CertificateChoices::Certificate(x) => {
                x.to_der().ok().and_then(|d| Certificate::from_der(&d).ok())
            }
            CertificateChoices::Other(_) => None,
        })
        .collect();
    let candidates: Vec<Certificate> = certificate_pems
        .iter()
        .filter_map(|pem| Certificate::from_pem(pem).ok())
        .collect();

    // CMS_verify: every signer must verify.
    let mut signers = Vec::new();
    for si in signed.signer_infos.0.iter() {
        let Some(signer) = embedded.iter().find(|c| signer_matches(&si.sid, c)) else {
            debug!(target: LOG, "signer certificate not found in the CMS");
            return false;
        };
        let digest_oid = si.digest_alg.oid.to_string();
        let Some(sig_oid) = rsa_signature_oid(&si.signature_algorithm.oid, &digest_oid) else {
            warn!(target: LOG, "unsupported CMS signature algorithm {}", si.signature_algorithm.oid);
            return false;
        };
        let Some(content_digest) = digest(&digest_oid, data) else {
            return false;
        };
        let signed_bytes = match &si.signed_attrs {
            Some(attrs) => {
                let md = attrs.iter().find(|a| a.oid == oid(OID_MESSAGE_DIGEST));
                let Some(md) = md.and_then(|a| a.values.iter().next()) else {
                    return false;
                };
                let Ok(md) = md.decode_as::<OctetString>() else {
                    return false;
                };
                if md.as_bytes() != content_digest.as_slice() {
                    debug!(target: LOG, "CMS message digest mismatch");
                    return false;
                }
                let Ok(der) = attrs.to_der() else {
                    return false;
                };
                der
            }
            None => data.to_vec(),
        };
        if !verify_rsa(
            sig_oid,
            signer.spki_der(),
            &signed_bytes,
            si.signature.as_bytes(),
        ) {
            debug!(target: LOG, "CMS signature does not verify");
            return false;
        }
        signers.push(&si.sid);
    }
    if signers.is_empty() {
        return false;
    }
    // CMS_SignerInfo_cert_cmp against the folder users' certificates.
    candidates
        .iter()
        .any(|c| signers.iter().any(|sid| signer_matches(sid, c)))
}

#[cfg(test)]
mod tests;
