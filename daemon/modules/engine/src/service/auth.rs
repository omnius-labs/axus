use std::{path::Path, sync::Arc};

use argon2::{Argon2, PasswordHash, PasswordHasher as _, PasswordVerifier as _, password_hash::SaltString};
use async_trait::async_trait;
use chrono::{Duration, Utc};
use rand::RngExt as _;
use sha3::{Digest as _, Sha3_256};

use omnius_core_base::clock::Clock;

use crate::{base::runtime::Shutdown, prelude::*};

use self::repo::AuthRepo;

mod repo;

const SESSION_LIFETIME_DAYS: i64 = 30;
const LAST_SEEN_INTERVAL_MINUTES: i64 = 5;
const MIN_PASSWORD_BYTES: usize = 8;

/// The single owner and the server-side sessions that prove a login.
///
/// A session token is 32 random bytes in hexadecimal. Only its SHA3-256 hash is stored, so the database cannot be used to sign in.
#[derive(Clone)]
pub struct AuthService {
    repo: Arc<AuthRepo>,
    clock: Arc<dyn Clock<Utc> + Send + Sync>,
}

impl AuthService {
    pub(crate) async fn open(dir: &Path, clock: Arc<dyn Clock<Utc> + Send + Sync>) -> Result<Self> {
        Ok(Self {
            repo: Arc::new(AuthRepo::open(dir).await?),
            clock,
        })
    }

    pub(crate) fn closer(&self) -> Arc<dyn Shutdown + Send + Sync> {
        Arc::new(AuthStoreCloser { repo: self.repo.clone() })
    }

    /// Whether the owner has registered.
    pub async fn initialized(&self) -> Result<bool> {
        self.repo.owner_exists().await
    }

    /// Registers the owner only when none exists, so two concurrent calls cannot create two owners.
    ///
    /// Returns [`ErrorKind::InvalidFormat`] for an empty name or a password shorter than 8 bytes, and
    /// [`ErrorKind::AlreadyExists`] when an owner is already registered.
    pub async fn setup(&self, name: &str, password: &str) -> Result<()> {
        if name.is_empty() || password.len() < MIN_PASSWORD_BYTES {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the owner name must not be empty and the password must have at least 8 bytes"));
        }
        let hash = Self::hash_password(password).await?;
        if !self.repo.insert_owner_if_absent(name, &hash, self.clock.now()).await? {
            return Err(Error::new(ErrorKind::AlreadyExists).with_message("the owner is already registered"));
        }
        Ok(())
    }

    /// Returns a new opaque session token when the credentials match.
    pub async fn login(&self, name: &str, password: &str) -> Result<Option<String>> {
        let Some(owner) = self.repo.owner().await? else {
            return Ok(None);
        };
        let verified = Self::verify_password(password, &owner.password_hash).await?;
        if owner.name != name || !verified {
            return Ok(None);
        }
        let token = hex::encode(rand::random::<[u8; 32]>());
        let now = self.clock.now();
        self.repo
            .insert_session(&Self::hash_token(&token), now, now + Duration::days(SESSION_LIFETIME_DAYS))
            .await?;
        Ok(Some(token))
    }

    /// Revokes the session. An unknown token is not an error.
    pub async fn logout(&self, token: &str) -> Result<()> {
        self.repo.delete_session(&Self::hash_token(token)).await
    }

    /// Whether the token names a live session. An expired session is deleted, and use refreshes its last-seen time at most every 5 minutes.
    pub async fn authenticate(&self, token: &str) -> Result<bool> {
        let hash = Self::hash_token(token);
        let Some(session) = self.repo.session(&hash).await? else {
            return Ok(false);
        };
        let now = self.clock.now();
        if session.expires_at <= now {
            self.repo.delete_session(&hash).await?;
            return Ok(false);
        }
        if now - session.last_seen_at >= Duration::minutes(LAST_SEEN_INTERVAL_MINUTES) {
            self.repo.touch_session(&hash, now).await?;
        }
        Ok(true)
    }

    async fn hash_password(password: &str) -> Result<String> {
        let password = password.to_owned();
        tokio::task::spawn_blocking(move || {
            // The salt only has to be unique. Use the crate's rand so the salt does not depend on password-hash's optional rand_core feature.
            let salt = SaltString::encode_b64(&rand::rng().random::<[u8; 16]>()).map_err(|error| Error::new(ErrorKind::CryptoError).with_message(error.to_string()))?;
            let hash = Argon2::default()
                .hash_password(password.as_bytes(), &salt)
                .map_err(|error| Error::new(ErrorKind::CryptoError).with_message(error.to_string()))?;
            Ok(hash.to_string())
        })
        .await
        .map_err(|error| Error::new(ErrorKind::TaskError).with_message(error.to_string()))?
    }

    async fn verify_password(password: &str, stored_hash: &str) -> Result<bool> {
        let password = password.to_owned();
        let stored_hash = stored_hash.to_owned();
        tokio::task::spawn_blocking(move || {
            let parsed = PasswordHash::new(&stored_hash).map_err(|error| Error::new(ErrorKind::CryptoError).with_message(error.to_string()))?;
            Ok(Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
        })
        .await
        .map_err(|error| Error::new(ErrorKind::TaskError).with_message(error.to_string()))?
    }

    fn hash_token(token: &str) -> String {
        let mut hasher = Sha3_256::new();
        hasher.update(token.as_bytes());
        hex::encode(hasher.finalize())
    }
}

/// Closes the owner database when the engine stops.
struct AuthStoreCloser {
    repo: Arc<AuthRepo>,
}

#[async_trait]
impl Shutdown for AuthStoreCloser {
    async fn shutdown(&self) {
        self.repo.shutdown().await;
    }
}

#[cfg(test)]
mod tests;
