mod repo;

use std::{path::Path, sync::Arc};

use argon2::{Argon2, PasswordHash, PasswordHasher as _, PasswordVerifier as _};
use async_trait::async_trait;
use jiff::SignedDuration;
use sha3::{Digest as _, Sha3_256};

use omnius_core_base::clock::Clock;

use crate::{base::lifecycle::Shutdown, prelude::*};

use self::repo::AuthRepo;

const MIN_PASSWORD_BYTES: usize = 8;
const SESSION_LIFETIME_DAYS: i64 = 30;
const LAST_SEEN_INTERVAL_MINUTES: i64 = 5;

/// The single owner and the server-side sessions that prove a login.
pub struct AuthService {
    repo: AuthRepo,
    clock: Arc<dyn Clock + Send + Sync>,
}

#[async_trait]
impl Shutdown for AuthService {
    /// Closes the database pool so the owner releases its state directory.
    async fn shutdown(&self) {
        self.repo.shutdown().await;
    }
}

impl AuthService {
    pub(crate) async fn open(dir: &Path, clock: Arc<dyn Clock + Send + Sync>) -> Result<Self> {
        Ok(Self {
            repo: AuthRepo::open(dir).await?,
            clock,
        })
    }

    pub async fn initialized(&self) -> Result<bool> {
        self.repo.has_owner().await
    }

    /// Registers the owner, which succeeds once.
    pub async fn setup(&self, name: &str, password: &str) -> Result<()> {
        if name.is_empty() || password.len() < MIN_PASSWORD_BYTES {
            return Err(
                Error::new(ErrorKind::InvalidFormat).with_message(format!("the owner name must not be empty and the password must have at least {MIN_PASSWORD_BYTES} bytes"))
            );
        }
        let hash = Self::hash_password(password)?;
        if !self.repo.insert_owner(name, &hash, self.clock.now()).await? {
            return Err(Error::new(ErrorKind::AlreadyExists).with_message("the owner is already registered"));
        }
        Ok(())
    }

    /// Returns a new opaque session token when the credentials match.
    pub async fn login(&self, name: &str, password: &str) -> Result<Option<String>> {
        let Some(owner) = self.repo.find_owner().await? else {
            return Ok(None);
        };
        let hash = PasswordHash::new(&owner.password_hash).map_err(|error| Error::new(ErrorKind::UnexpectedError).with_message(error.to_string()))?;
        let verified = Argon2::default().verify_password(password.as_bytes(), &hash).is_ok();
        if owner.name != name || !verified {
            return Ok(None);
        }
        let token = hex::encode(rand::random::<[u8; 32]>());
        let now = self.clock.now();
        let expires_at = now + SignedDuration::from_hours(24 * SESSION_LIFETIME_DAYS);
        self.repo.insert_session(&Self::hash_token(&token), now, expires_at).await?;
        Ok(Some(token))
    }

    pub async fn logout(&self, token: &str) -> Result<()> {
        self.repo.delete_session(&Self::hash_token(token)).await
    }

    /// Whether the token names a session that has not expired.
    pub async fn authenticate(&self, token: &str) -> Result<bool> {
        let hash = Self::hash_token(token);
        let Some(session) = self.repo.find_session(&hash).await? else {
            return Ok(false);
        };
        let now = self.clock.now();
        if session.expires_at <= now {
            self.repo.delete_session(&hash).await?;
            return Ok(false);
        }
        if now - session.last_seen_at >= SignedDuration::from_mins(LAST_SEEN_INTERVAL_MINUTES) {
            self.repo.update_last_seen(&hash, now).await?;
        }
        Ok(true)
    }

    fn hash_password(password: &str) -> Result<String> {
        let hash = Argon2::default()
            .hash_password(password.as_bytes())
            .map_err(|error| Error::new(ErrorKind::UnexpectedError).with_message(error.to_string()))?;
        Ok(hash.to_string())
    }

    fn hash_token(token: &str) -> String {
        let mut hasher = Sha3_256::new();
        hasher.update(token.as_bytes());
        hex::encode(hasher.finalize())
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use testresult::TestResult;

    use omnius_core_base::clock::FakeClockUtc;

    use super::*;

    fn clock(time: &str) -> Arc<FakeClockUtc> {
        Arc::new(FakeClockUtc::new(time.parse::<Timestamp>().unwrap()))
    }

    // Concurrency: both requests pass a check that runs before the insert, so only the insert itself can keep the owner single.
    #[tokio::test]
    async fn only_one_of_two_concurrent_setups_registers_the_owner() -> TestResult {
        let dir = tempfile::tempdir()?;
        let auth = AuthService::open(dir.path(), clock("2027-01-01T00:00:00Z")).await?;
        let (first, second) = tokio::join!(auth.setup("first", "password123"), auth.setup("second", "password123"));
        assert!(first.is_ok() != second.is_ok(), "{first:?} {second:?}");
        let (name, rejected) = if first.is_ok() { ("first", second) } else { ("second", first) };
        assert_eq!(*rejected.unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert!(auth.login(name, "password123").await?.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn a_session_outlives_a_restart_and_ends_after_its_lifetime() -> TestResult {
        let dir = tempfile::tempdir()?;
        let auth = AuthService::open(dir.path(), clock("2027-01-01T00:00:00Z")).await?;
        auth.setup("owner", "password123").await?;
        let token = auth.login("owner", "password123").await?.unwrap();
        auth.shutdown().await;

        for (time, valid) in [("2027-01-30T23:59:59Z", true), ("2027-01-31T00:00:00Z", false)] {
            let auth = AuthService::open(dir.path(), clock(time)).await?;
            assert_eq!(auth.authenticate(&token).await?, valid, "{time}");
            auth.shutdown().await;
        }
        Ok(())
    }
}
