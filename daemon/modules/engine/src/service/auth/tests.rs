use std::{path::Path, sync::Arc};

use argon2::password_hash::SaltString;
use chrono::{DateTime, Utc};
use omnius_core_base::clock::FakeClockUtc;
use omnius_core_migration::sqlite::{MigrationRequest, SqliteMigrator};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool};
use testresult::TestResult;

use super::*;

/// SHA3-256 of [`Harness::BASELINE_TOKEN`], pinned so that a change of the hashing scheme fails a test.
const BASELINE_TOKEN_HASH: &str = "fe202305d790094cd0e42d8e7b37619623e9e5b33d342c946f63e9c7a1d5fbca";

/// Helpers shared by the auth tests.
struct Harness;

impl Harness {
    const BASELINE_TOKEN: &'static str = "baseline-session-token";
    const PASSWORD: &'static str = "password123";

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(seconds, 0).unwrap()
    }

    fn clock() -> Arc<FakeClockUtc> {
        Arc::new(FakeClockUtc::new(Self::at(1_000_000)))
    }

    async fn open(dir: &Path, clock: &Arc<FakeClockUtc>) -> Result<AuthService> {
        AuthService::open(dir, clock.clone()).await
    }

    /// Creates the database the way the daemon's former owner store did, with an owner and one live session.
    async fn write_baseline(dir: &Path, clock: &FakeClockUtc) -> TestResult {
        std::fs::create_dir_all(dir)?;
        let options = SqliteConnectOptions::new().filename(dir.join("sqlite.db")).create_if_missing(true);
        let db = SqlitePool::connect_with(options).await?;
        let requests = vec![MigrationRequest {
            name: "2026-11-07_owner".to_string(),
            queries: r#"
CREATE TABLE IF NOT EXISTS owner (
    id INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
    name TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    created_at TIMESTAMP NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT NOT NULL PRIMARY KEY,
    created_at TIMESTAMP NOT NULL,
    expires_at TIMESTAMP NOT NULL,
    last_seen_at TIMESTAMP NOT NULL
);
"#
            .to_string(),
        }];
        SqliteMigrator::migrate(&db, requests).await.map_err(|error| error.to_string())?;

        let salt = SaltString::encode_b64(b"fixed-salt-16byt")?;
        let hash = Argon2::default().hash_password(Self::PASSWORD.as_bytes(), &salt)?.to_string();
        let now = clock.now();
        sqlx::query("INSERT INTO owner (id, name, password_hash, created_at) VALUES (1, 'owner', ?, ?)")
            .bind(hash)
            .bind(now.naive_utc())
            .execute(&db)
            .await?;
        sqlx::query("INSERT INTO sessions (token_hash, created_at, expires_at, last_seen_at) VALUES (?, ?, ?, ?)")
            .bind(BASELINE_TOKEN_HASH)
            .bind(now.naive_utc())
            .bind((now + chrono::Duration::days(30)).naive_utc())
            .bind(now.naive_utc())
            .execute(&db)
            .await?;
        db.close().await;
        Ok(())
    }

    async fn last_seen(service: &AuthService, token: &str) -> Result<DateTime<Utc>> {
        let session = service.repo.session(&AuthService::hash_token(token)).await?;
        Ok(session.expect("a stored session").last_seen_at)
    }
}

#[tokio::test]
async fn registration_login_and_logout() -> TestResult {
    let dir = tempfile::tempdir()?;
    let clock = Harness::clock();
    let service = Harness::open(dir.path(), &clock).await?;

    assert!(!service.initialized().await?);
    assert!(service.login("owner", Harness::PASSWORD).await?.is_none(), "no owner yet");
    service.setup("owner", Harness::PASSWORD).await?;
    assert!(service.initialized().await?);

    assert!(service.login("owner", "wrong-password").await?.is_none());
    assert!(service.login("someone", Harness::PASSWORD).await?.is_none());
    let token = service.login("owner", Harness::PASSWORD).await?.expect("a session");
    assert_eq!(token.len(), 64);
    assert!(service.authenticate(&token).await?);
    assert!(!service.authenticate("unknown-token").await?);

    service.logout(&token).await?;
    assert!(!service.authenticate(&token).await?, "a revoked session is rejected");
    service.logout(&token).await?;
    Ok(())
}

#[tokio::test]
async fn setup_rejects_an_empty_name_and_a_short_password() -> TestResult {
    let dir = tempfile::tempdir()?;
    let service = Harness::open(dir.path(), &Harness::clock()).await?;

    assert_eq!(service.setup("", Harness::PASSWORD).await.unwrap_err().kind(), &ErrorKind::InvalidFormat);
    assert_eq!(service.setup("owner", "short").await.unwrap_err().kind(), &ErrorKind::InvalidFormat);
    assert!(!service.initialized().await?);
    // Eight bytes qualify even when they are fewer than eight characters.
    service.setup("owner", "パスワ").await?;
    Ok(())
}

#[tokio::test]
async fn concurrent_registrations_create_one_owner() -> TestResult {
    let dir = tempfile::tempdir()?;
    let service = Harness::open(dir.path(), &Harness::clock()).await?;

    let (first, second) = tokio::join!(service.setup("first", Harness::PASSWORD), service.setup("second", Harness::PASSWORD));
    let outcomes = [first, second];
    assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
    let loser = outcomes.iter().find_map(|outcome| outcome.as_ref().err()).unwrap();
    assert_eq!(loser.kind(), &ErrorKind::AlreadyExists);

    let winner = if outcomes[0].is_ok() { "first" } else { "second" };
    let other = if outcomes[0].is_ok() { "second" } else { "first" };
    assert!(service.login(winner, Harness::PASSWORD).await?.is_some());
    assert!(service.login(other, Harness::PASSWORD).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn a_session_survives_reopening_the_database() -> TestResult {
    let dir = tempfile::tempdir()?;
    let clock = Harness::clock();
    let service = Harness::open(dir.path(), &clock).await?;
    service.setup("owner", Harness::PASSWORD).await?;
    let token = service.login("owner", Harness::PASSWORD).await?.expect("a session");
    service.closer().shutdown().await;
    drop(service);

    let service = Harness::open(dir.path(), &clock).await?;
    assert!(service.initialized().await?);
    assert!(service.authenticate(&token).await?);
    assert_eq!(
        service.setup("other", Harness::PASSWORD).await.unwrap_err().kind(),
        &ErrorKind::AlreadyExists,
        "the owner is not registered twice"
    );
    Ok(())
}

#[tokio::test]
async fn a_database_from_the_baseline_migration_keeps_its_owner_and_session() -> TestResult {
    let dir = tempfile::tempdir()?;
    let clock = Harness::clock();
    Harness::write_baseline(dir.path(), &clock).await?;

    let service = Harness::open(dir.path(), &clock).await?;
    assert!(service.initialized().await?);
    assert!(service.authenticate(Harness::BASELINE_TOKEN).await?, "the original token is accepted");
    assert!(!service.authenticate("another-token").await?);
    assert!(service.login("owner", Harness::PASSWORD).await?.is_some(), "the original password still verifies");
    assert!(service.login("owner", "wrong-password").await?.is_none());
    assert_eq!(service.setup("other", Harness::PASSWORD).await.unwrap_err().kind(), &ErrorKind::AlreadyExists);
    service.closer().shutdown().await;
    drop(service);

    // Opening twice runs the migration twice without harm.
    let service = Harness::open(dir.path(), &clock).await?;
    assert!(service.authenticate(Harness::BASELINE_TOKEN).await?);
    Ok(())
}

#[tokio::test]
async fn only_the_hash_of_a_token_is_stored() -> TestResult {
    let dir = tempfile::tempdir()?;
    let service = Harness::open(dir.path(), &Harness::clock()).await?;
    service.setup("owner", Harness::PASSWORD).await?;
    let token = service.login("owner", Harness::PASSWORD).await?.expect("a session");

    assert!(service.repo.session(&token).await?.is_none(), "the token itself is not a key");
    assert!(service.repo.session(&AuthService::hash_token(&token)).await?.is_some());
    assert_eq!(AuthService::hash_token(Harness::BASELINE_TOKEN), BASELINE_TOKEN_HASH);
    Ok(())
}

#[tokio::test]
async fn a_session_expires_after_thirty_days_and_is_deleted() -> TestResult {
    let dir = tempfile::tempdir()?;
    let clock = Harness::clock();
    let service = Harness::open(dir.path(), &clock).await?;
    service.setup("owner", Harness::PASSWORD).await?;
    let token = service.login("owner", Harness::PASSWORD).await?.expect("a session");

    clock.advance(std::time::Duration::from_secs(30 * 24 * 60 * 60 - 1));
    assert!(service.authenticate(&token).await?, "one second before the expiry");
    clock.advance(std::time::Duration::from_secs(1));
    assert!(!service.authenticate(&token).await?, "at the expiry");
    assert!(service.repo.session(&AuthService::hash_token(&token)).await?.is_none(), "the expired row is deleted");
    Ok(())
}

#[tokio::test]
async fn use_refreshes_the_last_seen_time_at_most_every_five_minutes() -> TestResult {
    let dir = tempfile::tempdir()?;
    let clock = Harness::clock();
    let service = Harness::open(dir.path(), &clock).await?;
    service.setup("owner", Harness::PASSWORD).await?;
    let token = service.login("owner", Harness::PASSWORD).await?.expect("a session");
    let created = clock.now();

    clock.advance(std::time::Duration::from_secs(5 * 60 - 1));
    assert!(service.authenticate(&token).await?);
    assert_eq!(Harness::last_seen(&service, &token).await?, created, "not refreshed within five minutes");

    clock.advance(std::time::Duration::from_secs(1));
    assert!(service.authenticate(&token).await?);
    assert_eq!(Harness::last_seen(&service, &token).await?, clock.now(), "refreshed after five minutes");
    Ok(())
}
