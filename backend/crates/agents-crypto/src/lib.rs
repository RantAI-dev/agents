//! Envelope AES-256-GCM encryption bound to row-level Additional Authenticated Data (AAD).
//!
//! Every ciphertext is cryptographically tied to `(tenant_id, table, row_id, column, key_version)`
//! so moving encrypted bytes between tenants, rows, or columns fails authentication.

use std::collections::HashMap;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use agents_kernel::TenantId;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

const DEK_LEN: usize = 32;
const NONCE_LEN: usize = 12;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("unknown key version {0}")]
    UnknownKeyVersion(u32),
    #[error("invalid key material length: expected 32 bytes")]
    InvalidKeyLength,
    #[error("invalid base64 key material")]
    InvalidBase64,
    #[error("encryption failed")]
    EncryptFailed,
    #[error("decryption failed or AAD mismatch")]
    DecryptFailed,
}

/// Cryptographic context bound as AAD to both the wrapped DEK and encrypted payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeAad<'a> {
    pub tenant_id: TenantId,
    pub table: &'a str,
    pub row_id: &'a str,
    pub column: &'a str,
    pub key_version: u32,
}

impl EnvelopeAad<'_> {
    /// Length-prefixed canonical encoding so delimiter collisions cannot forge AAD equality.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(96);
        let tenant = self.tenant_id.to_string();
        for part in [tenant.as_str(), self.table, self.row_id, self.column] {
            let len = u32::try_from(part.len()).unwrap_or(u32::MAX);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(part.as_bytes());
        }
        out.extend_from_slice(&self.key_version.to_be_bytes());
        out
    }
}

/// Serialized envelope stored in Postgres bytea/jsonb columns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SealedEnvelope {
    pub key_version: u32,
    pub dek_nonce_b64: String,
    pub wrapped_dek_b64: String,
    pub payload_nonce_b64: String,
    pub ciphertext_b64: String,
}

/// Key Encryption Key (KEK) provider abstraction (File/Env for On-Premise, KMS/Vault for Cloud).
pub trait KekProvider: Send + Sync {
    fn active_version(&self) -> u32;
    /// Returns the 32-byte KEK for `version`.
    ///
    /// # Errors
    /// Returns `CryptoError::UnknownKeyVersion` if the version is retired or missing.
    fn kek(&self, version: u32) -> Result<Zeroizing<[u8; DEK_LEN]>, CryptoError>;
}

/// Static key-ring KEK provider supporting zero-downtime key rotation across versions.
pub struct KeyRingKekProvider {
    active_version: u32,
    keys: HashMap<u32, Zeroizing<[u8; DEK_LEN]>>,
}

impl KeyRingKekProvider {
    /// Builds a key ring from `(version, base64_32_bytes)` pairs.
    ///
    /// # Errors
    /// Returns an error if base64 decoding fails, a key is not 32 bytes, or `active_version` is absent.
    pub fn from_base64_pairs(
        active_version: u32,
        pairs: impl IntoIterator<Item = (u32, String)>,
    ) -> Result<Self, CryptoError> {
        let mut keys = HashMap::new();
        for (version, b64) in pairs {
            let raw = STANDARD
                .decode(b64)
                .map_err(|_| CryptoError::InvalidBase64)?;
            let arr: [u8; DEK_LEN] = raw.try_into().map_err(|_| CryptoError::InvalidKeyLength)?;
            keys.insert(version, Zeroizing::new(arr));
        }
        if !keys.contains_key(&active_version) {
            return Err(CryptoError::UnknownKeyVersion(active_version));
        }
        Ok(Self {
            active_version,
            keys,
        })
    }
}

impl KekProvider for KeyRingKekProvider {
    fn active_version(&self) -> u32 {
        self.active_version
    }

    fn kek(&self, version: u32) -> Result<Zeroizing<[u8; DEK_LEN]>, CryptoError> {
        self.keys
            .get(&version)
            .cloned()
            .ok_or(CryptoError::UnknownKeyVersion(version))
    }
}

/// Encrypts `plaintext` with a fresh random 256-bit DEK wrapped by the active KEK.
///
/// # Errors
/// Returns `CryptoError` if the active KEK is unavailable or AEAD sealing fails.
pub fn seal(
    provider: &dyn KekProvider,
    tenant_id: TenantId,
    table: &str,
    row_id: &str,
    column: &str,
    plaintext: &[u8],
) -> Result<SealedEnvelope, CryptoError> {
    let key_version = provider.active_version();
    let kek = provider.kek(key_version)?;
    let aad = EnvelopeAad {
        tenant_id,
        table,
        row_id,
        column,
        key_version,
    }
    .to_bytes();

    let mut dek = Zeroizing::new([0u8; DEK_LEN]);
    let mut dek_nonce_bytes = [0u8; NONCE_LEN];
    let mut payload_nonce_bytes = [0u8; NONCE_LEN];
    let mut rng = rand::rngs::OsRng;
    rng.fill_bytes(dek.as_mut());
    rng.fill_bytes(&mut dek_nonce_bytes);
    rng.fill_bytes(&mut payload_nonce_bytes);

    let kek_cipher =
        Aes256Gcm::new_from_slice(kek.as_ref()).map_err(|_| CryptoError::InvalidKeyLength)?;
    let wrapped_dek = kek_cipher
        .encrypt(
            Nonce::from_slice(&dek_nonce_bytes),
            Payload {
                msg: dek.as_ref(),
                aad: &aad,
            },
        )
        .map_err(|_| CryptoError::EncryptFailed)?;

    let dek_cipher =
        Aes256Gcm::new_from_slice(dek.as_ref()).map_err(|_| CryptoError::InvalidKeyLength)?;
    let ciphertext = dek_cipher
        .encrypt(
            Nonce::from_slice(&payload_nonce_bytes),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| CryptoError::EncryptFailed)?;

    Ok(SealedEnvelope {
        key_version,
        dek_nonce_b64: STANDARD.encode(dek_nonce_bytes),
        wrapped_dek_b64: STANDARD.encode(wrapped_dek),
        payload_nonce_b64: STANDARD.encode(payload_nonce_bytes),
        ciphertext_b64: STANDARD.encode(ciphertext),
    })
}

/// Unwraps the DEK and decrypts `envelope`, verifying the exact row-level AAD.
///
/// # Errors
/// Returns `CryptoError::DecryptFailed` on ciphertext tampering or tenant/row/column AAD mismatch.
pub fn open(
    provider: &dyn KekProvider,
    tenant_id: TenantId,
    table: &str,
    row_id: &str,
    column: &str,
    envelope: &SealedEnvelope,
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let kek = provider.kek(envelope.key_version)?;
    let aad = EnvelopeAad {
        tenant_id,
        table,
        row_id,
        column,
        key_version: envelope.key_version,
    }
    .to_bytes();

    let dek_nonce_vec = STANDARD
        .decode(&envelope.dek_nonce_b64)
        .map_err(|_| CryptoError::DecryptFailed)?;
    let payload_nonce_vec = STANDARD
        .decode(&envelope.payload_nonce_b64)
        .map_err(|_| CryptoError::DecryptFailed)?;
    if dek_nonce_vec.len() != NONCE_LEN || payload_nonce_vec.len() != NONCE_LEN {
        return Err(CryptoError::DecryptFailed);
    }
    let wrapped_dek = STANDARD
        .decode(&envelope.wrapped_dek_b64)
        .map_err(|_| CryptoError::DecryptFailed)?;
    let ciphertext = STANDARD
        .decode(&envelope.ciphertext_b64)
        .map_err(|_| CryptoError::DecryptFailed)?;

    let kek_cipher =
        Aes256Gcm::new_from_slice(kek.as_ref()).map_err(|_| CryptoError::InvalidKeyLength)?;
    let dek = Zeroizing::new(
        kek_cipher
            .decrypt(
                Nonce::from_slice(&dek_nonce_vec),
                Payload {
                    msg: &wrapped_dek,
                    aad: &aad,
                },
            )
            .map_err(|_| CryptoError::DecryptFailed)?,
    );
    if dek.len() != DEK_LEN {
        return Err(CryptoError::DecryptFailed);
    }

    let dek_cipher =
        Aes256Gcm::new_from_slice(dek.as_ref()).map_err(|_| CryptoError::InvalidKeyLength)?;
    let plaintext = dek_cipher
        .decrypt(
            Nonce::from_slice(&payload_nonce_vec),
            Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| CryptoError::DecryptFailed)?;
    Ok(Zeroizing::new(plaintext))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ring() -> Result<KeyRingKekProvider, CryptoError> {
        KeyRingKekProvider::from_base64_pairs(
            2,
            [
                (1, STANDARD.encode([0x11u8; 32])),
                (2, STANDARD.encode([0x22u8; 32])),
            ],
        )
    }

    #[test]
    fn round_trip_and_cross_tenant_aad_rejection() -> Result<(), CryptoError> {
        let ring = test_ring()?;
        let tenant_a = TenantId::new();
        let tenant_b = TenantId::new();
        let secret = b"mcp-oauth-refresh-token-secret";

        let env = seal(&ring, tenant_a, "mcp_connections", "row-1", "token", secret)?;
        let opened = open(&ring, tenant_a, "mcp_connections", "row-1", "token", &env)?;
        assert_eq!(opened.as_slice(), secret);

        // Moving ciphertext to another tenant, row, or column MUST fail authentication.
        assert!(open(&ring, tenant_b, "mcp_connections", "row-1", "token", &env).is_err());
        assert!(open(&ring, tenant_a, "mcp_connections", "row-2", "token", &env).is_err());
        assert!(open(&ring, tenant_a, "mcp_connections", "row-1", "other", &env).is_err());
        Ok(())
    }

    #[test]
    fn supports_kek_rotation_across_versions() -> Result<(), CryptoError> {
        let ring_v1 =
            KeyRingKekProvider::from_base64_pairs(1, [(1, STANDARD.encode([0x11u8; 32]))])?;
        let ring_v2 = test_ring()?;
        let tenant = TenantId::new();

        let sealed_v1 = seal(
            &ring_v1,
            tenant,
            "mcp_connections",
            "row-9",
            "token",
            b"v1-secret",
        )?;
        assert_eq!(sealed_v1.key_version, 1);
        let opened_by_v2 = open(
            &ring_v2,
            tenant,
            "mcp_connections",
            "row-9",
            "token",
            &sealed_v1,
        )?;
        assert_eq!(opened_by_v2.as_slice(), b"v1-secret");
        Ok(())
    }
}
