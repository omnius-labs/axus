use std::path::Path;

use chrono::{DateTime, NaiveDateTime, Utc};
use omnius_core_migration::sqlite::{MigrationRequest, SqliteMigrator};
use sqlx::{Row as _, sqlite::SqlitePool};

use crate::prelude::*;

const DATABASE_FILE_NAME: &str = "sqlite.db";

/// The stored owner credentials.
pub(crate) struct StoredOwner {
    pub name: String,
    pub password_hash: String,
}

/// The stored times of one session.
pub(crate) struct StoredSession {
    pub expires_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
}

/// Stores the single owner and the hashed session tokens in SQLite.
pub(crate) struct AuthRepo {
    db: SqlitePool,
}

impl AuthRepo {
    pub async fn open(dir: &Path) -> Result<Self> {
        tokio::fs::create_dir_all(dir).await?;
        let path = dir.join(DATABASE_FILE_NAME);
        let path = path
            .to_str()
            .ok_or_else(|| Error::new(ErrorKind::UnexpectedError).with_message("invalid owner database path"))?;
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Full)
            .busy_timeout(std::time::Duration::from_secs(10));
        let db = SqlitePool::connect_with(options).await?;
        Self::migrate(&db).await?;
        Ok(Self { db })
    }

    /// The migration name and schema are those of the daemon's former owner store, so an existing database opens unchanged.
    async fn migrate(db: &SqlitePool) -> Result<()> {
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
        SqliteMigrator::migrate(db, requests)
            .await
            .map_err(|error| Error::new(ErrorKind::DatabaseError).with_message(error.to_string()))?;
        Ok(())
    }

    pub async fn owner_exists(&self) -> Result<bool> {
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(1) FROM owner").fetch_one(&self.db).await?;
        Ok(count > 0)
    }

    /// Inserts the owner only when none exists and reports whether this call inserted it.
    pub async fn insert_owner_if_absent(&self, name: &str, password_hash: &str, now: DateTime<Utc>) -> Result<bool> {
        let changed = sqlx::query(
            r#"
INSERT INTO owner (id, name, password_hash, created_at)
    SELECT 1, ?, ?, ?
    WHERE NOT EXISTS (SELECT 1 FROM owner)
"#,
        )
        .bind(name)
        .bind(password_hash)
        .bind(now.naive_utc())
        .execute(&self.db)
        .await?
        .rows_affected();
        Ok(changed == 1)
    }

    pub async fn owner(&self) -> Result<Option<StoredOwner>> {
        let row = sqlx::query("SELECT name, password_hash FROM owner WHERE id = 1").fetch_optional(&self.db).await?;
        Ok(row.map(|row| StoredOwner {
            name: row.get("name"),
            password_hash: row.get("password_hash"),
        }))
    }

    pub async fn insert_session(&self, token_hash: &str, created_at: DateTime<Utc>, expires_at: DateTime<Utc>) -> Result<()> {
        sqlx::query("INSERT INTO sessions (token_hash, created_at, expires_at, last_seen_at) VALUES (?, ?, ?, ?)")
            .bind(token_hash)
            .bind(created_at.naive_utc())
            .bind(expires_at.naive_utc())
            .bind(created_at.naive_utc())
            .execute(&self.db)
            .await?;
        Ok(())
    }

    pub async fn session(&self, token_hash: &str) -> Result<Option<StoredSession>> {
        let row = sqlx::query("SELECT expires_at, last_seen_at FROM sessions WHERE token_hash = ?")
            .bind(token_hash)
            .fetch_optional(&self.db)
            .await?;
        Ok(row.map(|row| {
            let expires_at: NaiveDateTime = row.get("expires_at");
            let last_seen_at: NaiveDateTime = row.get("last_seen_at");
            StoredSession {
                expires_at: DateTime::from_naive_utc_and_offset(expires_at, Utc),
                last_seen_at: DateTime::from_naive_utc_and_offset(last_seen_at, Utc),
            }
        }))
    }

    pub async fn touch_session(&self, token_hash: &str, now: DateTime<Utc>) -> Result<()> {
        sqlx::query("UPDATE sessions SET last_seen_at = ? WHERE token_hash = ?")
            .bind(now.naive_utc())
            .bind(token_hash)
            .execute(&self.db)
            .await?;
        Ok(())
    }

    pub async fn delete_session(&self, token_hash: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?").bind(token_hash).execute(&self.db).await?;
        Ok(())
    }

    pub async fn shutdown(&self) {
        self.db.close().await;
    }
}
