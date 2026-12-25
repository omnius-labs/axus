use std::{path::Path, sync::Arc};

use jiff::Timestamp;
use sqlx::sqlite::SqlitePool;

use omnius_core_base::clock::Clock;
use omnius_core_migration::sqlite::{MigrationRequest, SqliteMigrator};

use crate::{
    model::{Profile, ProfileId},
    prelude::*,
};

const DATABASE_FILE_NAME: &str = "sqlite.db";

/// The result of storing a received snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProfileReplaceResult {
    /// The stored snapshot was replaced or inserted.
    Replaced,
    /// The incoming snapshot is not newer, so the stored one was kept.
    Ignored,
    /// The incoming snapshot has the same update time and version but another body.
    Equivocation,
}

/// A signed Profile received from another node and the time it was fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FetchedProfile {
    pub profile: Profile,
    pub fetched_time: Timestamp,
}

/// The result of storing a fetched snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FetchedProfileReplaceResult {
    /// The fetched snapshot replaced the stored one.
    Replaced,
    /// The same snapshot was fetched again and its fetch time was updated.
    Unchanged,
    /// The fetched snapshot is older than the stored one and was not stored.
    Stale,
    /// The fetched snapshot has the same update time and version but another body.
    Equivocation,
}

/// Stores signed Profile bodies and the active flag in SQLite.
pub(crate) struct ProfileRepo {
    db: Arc<SqlitePool>,
    clock: Arc<dyn Clock + Send + Sync>,
}

impl ProfileRepo {
    pub async fn new(profile_dir: &Path, clock: Arc<dyn Clock + Send + Sync>) -> Result<Self> {
        tokio::fs::create_dir_all(profile_dir).await?;
        let path = profile_dir.join(DATABASE_FILE_NAME);
        let path = path.to_str().ok_or_else(|| Error::new(ErrorKind::UnexpectedError).with_message("Invalid path"))?;

        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Full)
            .busy_timeout(std::time::Duration::from_secs(10));

        #[cfg(target_os = "macos")]
        let options = options.pragma("fullfsync", "ON");

        let db = Arc::new(SqlitePool::connect_with(options).await?);
        Self::migrate(db.as_ref()).await?;

        Ok(Self { db, clock })
    }

    async fn migrate(db: &SqlitePool) -> Result<()> {
        let requests = vec![
            MigrationRequest {
                name: "2026-11-14_init".to_string(),
                queries: r#"
CREATE TABLE IF NOT EXISTS profiles (
    id TEXT NOT NULL PRIMARY KEY,
    value BLOB NOT NULL,
    version INTEGER NOT NULL,
    updated_time INTEGER NOT NULL,
    created_time INTEGER NOT NULL,
    active INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1))
);
CREATE UNIQUE INDEX IF NOT EXISTS unique_index_active_profile ON profiles (active) WHERE active = 1;
"#
                .to_string(),
            },
            MigrationRequest {
                name: "2026-11-15_fetched_profiles".to_string(),
                queries: r#"
CREATE TABLE IF NOT EXISTS fetched_profiles (
    id TEXT NOT NULL PRIMARY KEY,
    value BLOB NOT NULL,
    version INTEGER NOT NULL,
    updated_time INTEGER NOT NULL,
    fetched_time INTEGER NOT NULL
);
"#
                .to_string(),
            },
        ];

        SqliteMigrator::migrate(db, requests).await?;

        Ok(())
    }

    pub async fn get(&self, id: &ProfileId) -> Result<Option<Profile>> {
        let value: Option<(Vec<u8>,)> = sqlx::query_as(
            r#"
SELECT value
    FROM profiles
    WHERE id = ?
"#,
        )
        .bind(id.as_str())
        .fetch_optional(self.db.as_ref())
        .await?;

        value.map(|(value,)| Profile::import(&value)).transpose()
    }

    /// Every stored Profile, ordered by creation time and then by Profile ID.
    pub async fn list(&self) -> Result<Vec<Profile>> {
        let values: Vec<(Vec<u8>,)> = sqlx::query_as(
            r#"
SELECT value
    FROM profiles
    ORDER BY created_time ASC, id ASC
"#,
        )
        .fetch_all(self.db.as_ref())
        .await?;

        values.into_iter().map(|(value,)| Profile::import(&value)).collect()
    }

    pub async fn active(&self) -> Result<Option<Profile>> {
        let value: Option<(Vec<u8>,)> = sqlx::query_as(
            r#"
SELECT value
    FROM profiles
    WHERE active = 1
"#,
        )
        .fetch_optional(self.db.as_ref())
        .await?;

        value.map(|(value,)| Profile::import(&value)).transpose()
    }

    /// Inserts a body as inactive. Callers activate it separately.
    pub async fn insert(&self, profile: &Profile, created_time: Timestamp) -> Result<()> {
        let value = profile.export()?;
        sqlx::query(
            r#"
INSERT INTO profiles (id, value, version, updated_time, created_time, active)
    VALUES (?, ?, ?, ?, ?, 0)
"#,
        )
        .bind(profile.id().as_str())
        .bind(value)
        .bind(i64::try_from(profile.version())?)
        .bind(profile.updated_time())
        .bind(created_time.as_second())
        .execute(self.db.as_ref())
        .await?;

        Ok(())
    }

    /// Makes `id` the only active row.
    pub async fn activate(&self, id: &ProfileId) -> Result<()> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            r#"
UPDATE profiles
    SET active = 0
    WHERE active = 1
"#,
        )
        .execute(&mut *tx)
        .await?;
        let changed = sqlx::query(
            r#"
UPDATE profiles
    SET active = 1
    WHERE id = ?
"#,
        )
        .bind(id.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed == 0 {
            return Err(Error::new(ErrorKind::NotFound).with_message("profile not found"));
        }
        tx.commit().await?;

        Ok(())
    }

    pub(crate) async fn shutdown(&self) {
        self.db.close().await;
    }

    /// Replaces the stored snapshot only when `profile` is newer.
    pub async fn replace_if_newer(&self, profile: &Profile) -> Result<ProfileReplaceResult> {
        let now = self.clock.now();
        if !profile.is_updated_within_skew(now) {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("profile update time is too far in the future"));
        }
        let value = profile.export()?;

        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let current: Option<(Vec<u8>, i64, i64)> = sqlx::query_as(
            r#"
SELECT value, version, updated_time
    FROM profiles
    WHERE id = ?
"#,
        )
        .bind(profile.id().as_str())
        .fetch_optional(&mut *tx)
        .await?;

        let result = match current {
            None => {
                sqlx::query(
                    r#"
INSERT INTO profiles (id, value, version, updated_time, created_time, active)
    VALUES (?, ?, ?, ?, ?, 0)
"#,
                )
                .bind(profile.id().as_str())
                .bind(&value)
                .bind(i64::try_from(profile.version())?)
                .bind(profile.updated_time())
                .bind(now.as_second())
                .execute(&mut *tx)
                .await?;
                ProfileReplaceResult::Replaced
            }
            Some((current_value, current_version, current_updated_time)) => {
                let newer =
                    profile.updated_time() > current_updated_time || (profile.updated_time() == current_updated_time && i64::try_from(profile.version())? > current_version);
                let same_snapshot = profile.updated_time() == current_updated_time && i64::try_from(profile.version())? == current_version;
                if newer {
                    sqlx::query(
                        r#"
UPDATE profiles
    SET value = ?, version = ?, updated_time = ?
    WHERE id = ?
"#,
                    )
                    .bind(&value)
                    .bind(i64::try_from(profile.version())?)
                    .bind(profile.updated_time())
                    .bind(profile.id().as_str())
                    .execute(&mut *tx)
                    .await?;
                    ProfileReplaceResult::Replaced
                } else if same_snapshot && value != current_value {
                    ProfileReplaceResult::Equivocation
                } else {
                    ProfileReplaceResult::Ignored
                }
            }
        };

        tx.commit().await?;

        if result == ProfileReplaceResult::Equivocation {
            warn!(
                profile_id = %profile.id(),
                updated_time = profile.updated_time(),
                version = profile.version(),
                "ignoring an equivocating profile snapshot; the first body is kept"
            );
        }

        Ok(result)
    }

    /// Reads a fetched Profile and the time it was fetched.
    pub async fn get_fetched(&self, id: &ProfileId) -> Result<Option<FetchedProfile>> {
        let value: Option<(Vec<u8>, i64)> = sqlx::query_as(
            r#"
SELECT value, fetched_time
    FROM fetched_profiles
    WHERE id = ?
"#,
        )
        .bind(id.as_str())
        .fetch_optional(self.db.as_ref())
        .await?;

        value
            .map(|(value, fetched_time)| {
                Ok(FetchedProfile {
                    profile: Profile::import(&value)?,
                    fetched_time: Timestamp::from_second(fetched_time)
                        .map_err(|error| Error::from_error(error, ErrorKind::UnexpectedError).with_message("invalid fetched profile time"))?,
                })
            })
            .transpose()
    }

    /// Stores a fetched snapshot only when it is the same as or newer than the stored one.
    pub async fn replace_fetched_if_newer(&self, profile: &Profile, fetched_time: Timestamp) -> Result<FetchedProfileReplaceResult> {
        let now = self.clock.now();
        if !profile.is_updated_within_skew(now) {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("profile update time is too far in the future"));
        }
        let value = profile.export()?;
        let version = i64::try_from(profile.version())?;

        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let current: Option<(Vec<u8>, i64, i64)> = sqlx::query_as(
            r#"
SELECT value, version, updated_time
    FROM fetched_profiles
    WHERE id = ?
"#,
        )
        .bind(profile.id().as_str())
        .fetch_optional(&mut *tx)
        .await?;

        let result = match current {
            None => {
                sqlx::query(
                    r#"
INSERT INTO fetched_profiles (id, value, version, updated_time, fetched_time)
    VALUES (?, ?, ?, ?, ?)
"#,
                )
                .bind(profile.id().as_str())
                .bind(&value)
                .bind(version)
                .bind(profile.updated_time())
                .bind(fetched_time.as_second())
                .execute(&mut *tx)
                .await?;
                FetchedProfileReplaceResult::Replaced
            }
            Some((current_value, current_version, current_updated_time)) => {
                let newer = profile.updated_time() > current_updated_time || (profile.updated_time() == current_updated_time && version > current_version);
                if newer {
                    sqlx::query(
                        r#"
UPDATE fetched_profiles
    SET value = ?, version = ?, updated_time = ?, fetched_time = ?
    WHERE id = ?
"#,
                    )
                    .bind(&value)
                    .bind(version)
                    .bind(profile.updated_time())
                    .bind(fetched_time.as_second())
                    .bind(profile.id().as_str())
                    .execute(&mut *tx)
                    .await?;
                    FetchedProfileReplaceResult::Replaced
                } else if profile.updated_time() == current_updated_time && version == current_version {
                    if value == current_value {
                        sqlx::query(
                            r#"
UPDATE fetched_profiles
    SET fetched_time = ?
    WHERE id = ?
"#,
                        )
                        .bind(fetched_time.as_second())
                        .bind(profile.id().as_str())
                        .execute(&mut *tx)
                        .await?;
                        FetchedProfileReplaceResult::Unchanged
                    } else {
                        FetchedProfileReplaceResult::Equivocation
                    }
                } else {
                    FetchedProfileReplaceResult::Stale
                }
            }
        };

        tx.commit().await?;

        if result == FetchedProfileReplaceResult::Equivocation {
            warn!(
                profile_id = %profile.id(),
                updated_time = profile.updated_time(),
                version = profile.version(),
                "ignoring an equivocating fetched profile snapshot; the first body is kept"
            );
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use omnius_core_base::clock::{Clock as _, FakeClockUtc};
    use omnius_core_omnikit::generated::omni_sign::{OmniSignType, OmniSigner};
    use omnius_core_rocketpack::RocketPackStruct as _;
    use testresult::TestResult;

    use super::{FetchedProfileReplaceResult, ProfileReplaceResult, ProfileRepo};
    use crate::{
        model::{Profile, ProfileDraft, ProfileId},
        prelude::*,
    };

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(seconds).unwrap()
    }

    fn signer(name: &str) -> OmniSigner {
        OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, name).unwrap()
    }

    fn profile(signer: &OmniSigner, version: u64, updated_time: i64) -> Profile {
        Profile::sign(signer, version, at(updated_time), ProfileDraft::default()).unwrap()
    }

    /// A snapshot that differs from [`profile`] only in its body.
    fn other_body_profile(signer: &OmniSigner, version: u64, updated_time: i64) -> Result<Profile> {
        let draft = ProfileDraft {
            trusted: vec![ProfileId::new("Other", b"other-public-key")?],
            ..Default::default()
        };
        Profile::sign(signer, version, at(updated_time), draft)
    }

    async fn create_repo(dir: &std::path::Path) -> Result<(ProfileRepo, std::sync::Arc<FakeClockUtc>)> {
        let clock = std::sync::Arc::new(FakeClockUtc::new(at(1_000_000)));
        Ok((ProfileRepo::new(dir, clock.clone()).await?, clock))
    }

    // Data corruption: at most one stored row may be active, and `active` would hide a second one.
    #[tokio::test]
    async fn profile_repo_exactly_one_profile_is_active() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (repo, clock) = create_repo(dir.path()).await?;
        let first = profile(&signer("First"), 1, 1_000_000);
        let second = profile(&signer("Second"), 1, 1_000_000);
        repo.insert(&first, clock.now()).await?;
        repo.insert(&second, clock.now()).await?;

        repo.activate(first.id()).await?;
        assert_eq!(repo.active().await?, Some(first.clone()));
        repo.activate(second.id()).await?;
        assert_eq!(repo.active().await?, Some(second));

        let (active_count,): (i64,) = sqlx::query_as("SELECT COUNT(1) FROM profiles WHERE active = 1").fetch_one(repo.db.as_ref()).await?;
        assert_eq!(active_count, 1);
        assert!(repo.activate(&ProfileId::new("Missing", b"missing")?).await.is_err());
        Ok(())
    }

    // Data corruption: the database itself has to refuse a second active row. The store never writes one, so the test writes it directly.
    #[tokio::test]
    async fn profile_repo_a_partial_index_rejects_a_second_active_row() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (repo, clock) = create_repo(dir.path()).await?;
        let first = profile(&signer("First"), 1, 1_000_000);
        let second = profile(&signer("Second"), 1, 1_000_000);
        repo.insert(&first, clock.now()).await?;
        repo.insert(&second, clock.now()).await?;
        repo.activate(first.id()).await?;

        assert!(sqlx::query("UPDATE profiles SET active = 1").execute(repo.db.as_ref()).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn profile_repo_a_stored_profile_is_replaced_only_by_a_newer_one() -> TestResult {
        use ProfileReplaceResult::{Equivocation, Ignored, Replaced};

        let dir = tempfile::tempdir()?;
        let (repo, clock) = create_repo(dir.path()).await?;
        // The stored and the incoming snapshot are given as their version and update time.
        let cases = [
            ("a later update time", (1, 1_000_000), (2, 1_000_001), false, Replaced),
            ("an earlier update time", (2, 1_000_001), (1, 1_000_000), false, Ignored),
            ("the same time and a lower version", (2, 1_000_001), (1, 1_000_001), false, Ignored),
            ("the same time and a higher version", (1, 1_000_000), (2, 1_000_000), false, Replaced),
            ("the same time and version with another body", (1, 1_000_000), (1, 1_000_000), true, Equivocation),
            ("the same snapshot", (1, 1_000_000), (1, 1_000_000), false, Ignored),
        ];
        for (case, (version, time), (incoming_version, incoming_time), other_body, expected) in cases {
            let signer = signer("Anonymous");
            let current = profile(&signer, version, time);
            let incoming = if other_body {
                other_body_profile(&signer, incoming_version, incoming_time)?
            } else {
                profile(&signer, incoming_version, incoming_time)
            };
            repo.insert(&current, clock.now()).await?;

            assert_eq!(repo.replace_if_newer(&incoming).await?, expected, "{case}");
            let kept = if expected == Replaced { incoming } else { current };
            assert_eq!(repo.get(kept.id()).await?, Some(kept), "{case}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn profile_repo_an_update_time_more_than_five_minutes_ahead_is_rejected() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (repo, clock) = create_repo(dir.path()).await?;
        let now = clock.now().as_second();
        let limit = now + Profile::MAX_FUTURE_UPDATE_SKEW.as_secs() as i64;
        let signer = signer("Anonymous");
        let far_ahead = profile(&signer, 1, limit + 1);
        let at_limit = profile(&signer, 1, limit);

        assert!(repo.replace_if_newer(&far_ahead).await.is_err());
        assert!(repo.replace_fetched_if_newer(&far_ahead, clock.now()).await.is_err());
        assert_eq!(repo.replace_if_newer(&at_limit).await?, ProfileReplaceResult::Replaced);
        assert_eq!(repo.replace_fetched_if_newer(&at_limit, clock.now()).await?, FetchedProfileReplaceResult::Replaced);
        Ok(())
    }

    #[tokio::test]
    async fn profile_repo_a_replacement_preserves_the_creation_time() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (repo, clock) = create_repo(dir.path()).await?;
        let first_signer = signer("First");
        let first = profile(&first_signer, 1, 1_000_000);
        let other = profile(&signer("Other"), 1, 1_000_000);
        repo.insert(&first, at(900_000)).await?;
        repo.insert(&other, at(950_000)).await?;
        clock.advance(std::time::Duration::from_secs(10));
        let second = profile(&first_signer, 2, 1_000_001);
        repo.replace_if_newer(&second).await?;

        // The list is ordered by creation time, so the replaced Profile keeps its place.
        assert_eq!(repo.list().await?, vec![second, other]);
        Ok(())
    }

    // Data corruption: a stored Profile that was altered must not be read as valid.
    #[tokio::test]
    async fn profile_repo_a_stored_body_with_a_broken_signature_is_rejected() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (repo, clock) = create_repo(dir.path()).await?;
        let profile = profile(&signer("Anonymous"), 1, 1_000_000);
        repo.insert(&profile, clock.now()).await?;
        let mut tampered = profile.to_wire();
        tampered.signature[0] ^= 1;
        sqlx::query("UPDATE profiles SET value = ? WHERE id = ?")
            .bind(tampered.export()?)
            .bind(profile.id().as_str())
            .execute(repo.db.as_ref())
            .await?;

        assert!(repo.get(profile.id()).await.is_err());
        assert!(repo.list().await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn profile_repo_a_fetched_profile_is_replaced_only_by_a_newer_one() -> TestResult {
        use FetchedProfileReplaceResult::{Equivocation, Replaced, Stale, Unchanged};

        let dir = tempfile::tempdir()?;
        let (repo, _) = create_repo(dir.path()).await?;
        // The stored and the incoming snapshot are given as their version and update time.
        let cases = [
            ("a newer snapshot", (1, 1_000_000), (2, 1_000_001), false, Replaced, 1_000_020),
            ("the same snapshot", (1, 1_000_000), (1, 1_000_000), false, Unchanged, 1_000_020),
            ("an older snapshot", (2, 1_000_001), (1, 1_000_000), false, Stale, 1_000_010),
            ("the same time and version with another body", (1, 1_000_000), (1, 1_000_000), true, Equivocation, 1_000_010),
        ];
        for (case, (version, time), (incoming_version, incoming_time), other_body, expected, fetched_time) in cases {
            let signer = signer("Remote");
            let current = profile(&signer, version, time);
            let incoming = if other_body {
                other_body_profile(&signer, incoming_version, incoming_time)?
            } else {
                profile(&signer, incoming_version, incoming_time)
            };
            assert_eq!(repo.replace_fetched_if_newer(&current, at(1_000_010)).await?, Replaced, "{case}");

            assert_eq!(repo.replace_fetched_if_newer(&incoming, at(1_000_020)).await?, expected, "{case}");
            let kept = if expected == Replaced { incoming } else { current };
            let fetched = repo.get_fetched(kept.id()).await?.expect("the fetched profile is stored");
            assert_eq!((fetched.profile, fetched.fetched_time), (kept, at(fetched_time)), "{case}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn profile_repo_a_fetched_profile_is_not_owned_or_active() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (repo, _) = create_repo(dir.path()).await?;
        let fetched = profile(&signer("Remote"), 1, 1_000_000);
        repo.replace_fetched_if_newer(&fetched, at(1_000_010)).await?;

        assert_eq!(repo.get(fetched.id()).await?, None);
        assert_eq!(repo.list().await?, Vec::new());
        assert_eq!(repo.active().await?, None);
        Ok(())
    }
}
