//! Argon2id password hashing. The deliberately expensive work runs on `spawn_blocking`
//! behind a four-permit semaphore so a burst of sign-ins cannot starve the async runtime.

use std::sync::OnceLock;

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Argon2, Params};
use tokio::sync::Semaphore;

use crate::AuthError;

const MAX_CONCURRENT_HASHES: usize = 4;

static HASH_PERMITS: OnceLock<Semaphore> = OnceLock::new();

fn permits() -> &'static Semaphore {
    HASH_PERMITS.get_or_init(|| Semaphore::new(MAX_CONCURRENT_HASHES))
}

/// Hashes a password with Argon2id (19 MiB, 2 iterations, 1 lane) and returns a PHC string.
///
/// # Errors
/// Returns [`AuthError::HasherUnavailable`] if the blocking pool is gone or Argon2 fails.
pub async fn hash_password(password: &str) -> Result<String, AuthError> {
    let password = password.to_owned();
    let permit = permits()
        .acquire()
        .await
        .map_err(|_| AuthError::HasherUnavailable)?;
    let params = Params::DEFAULT;
    let result = tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
            .hash_password(password.as_bytes(), &salt)
            .map(|hash| hash.to_string())
    })
    .await
    .map_err(|_| AuthError::HasherUnavailable)?;
    drop(permit);
    result.map_err(|_| AuthError::HasherUnavailable)
}

/// Verifies a password against a PHC Argon2id hash. Malformed hashes simply do not match.
///
/// # Errors
/// Returns [`AuthError::HasherUnavailable`] if the blocking pool is gone.
pub async fn verify_password(password: &str, stored_hash: &str) -> Result<bool, AuthError> {
    let password = password.to_owned();
    let stored_hash = stored_hash.to_owned();
    let permit = permits()
        .acquire()
        .await
        .map_err(|_| AuthError::HasherUnavailable)?;
    let result = tokio::task::spawn_blocking(move || {
        let Ok(parsed) = PasswordHash::new(&stored_hash) else {
            return false;
        };
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
    .await
    .map_err(|_| AuthError::HasherUnavailable)?;
    drop(permit);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn argon2id_hash_verifies_and_uses_unique_salts() -> Result<(), Box<dyn std::error::Error>>
    {
        let first = hash_password("correct horse battery staple").await?;
        let second = hash_password("correct horse battery staple").await?;
        assert!(first.starts_with("$argon2id$"));
        assert_ne!(first, second);
        assert!(verify_password("correct horse battery staple", &first).await?);
        assert!(!verify_password("wrong password", &first).await?);
        assert!(!verify_password("anything", "not-a-phc-hash").await?);
        Ok(())
    }
}
