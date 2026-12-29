use std::{path::Path, str::FromStr, sync::Arc};

use jiff::Timestamp;
use parking_lot::Mutex;
use sqlx::QueryBuilder;
use sqlx::sqlite::SqlitePool;

use omnius_core_base::clock::Clock;
use omnius_core_migration::sqlite::{MigrationRequest, SqliteMigrator};

use crate::{base::storage::timestamp::StoredTimestamp, model::NodeProfile, prelude::*};

/// A node the store knows, with what the connection task needs to decide when to dial it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownNode {
    pub profile: NodeProfile,
    /// When this node was last observed alive, as unix seconds.
    pub last_seen: i64,
    /// How many dials in a row failed.
    pub fail_count: i64,
    /// When this node was last dialed, as unix seconds.
    pub last_attempt: i64,
}

impl KnownNode {
    /// The shortest wait after one failed dial, doubled for every further failure.
    pub const MIN_RETRY: std::time::Duration = std::time::Duration::from_secs(30);
    /// The longest wait after repeated failed dials.
    pub const MAX_RETRY: std::time::Duration = std::time::Duration::from_secs(30 * 60);

    /// Whether this node may be dialed now.
    ///
    /// A node that has never failed is always due; after a failure the wait doubles per failure up to `MAX_RETRY`.
    pub fn is_due(&self, now: Timestamp) -> bool {
        if self.fail_count <= 0 {
            return true;
        }

        let exponent = u32::try_from(self.fail_count.min(16)).unwrap_or(16);
        let retry = (Self::MIN_RETRY * 2u32.saturating_pow(exponent - 1)).min(Self::MAX_RETRY);
        let wait = retry.as_secs() as i64;
        now.as_second().saturating_sub(self.last_attempt) >= wait
    }
}

/// The parsed profiles of the last read, dropped whenever the store is written.
///
/// A fetch that started before a write must not restore its result after the write invalidated the cache, so the cache
/// records the generation that a fetch read and stores only the results of the same generation.
#[derive(Default)]
struct ProfileCache {
    state: Mutex<ProfileCacheState>,
}

#[derive(Default)]
struct ProfileCacheState {
    generation: u64,
    profiles: Option<Vec<KnownNode>>,
}

impl ProfileCache {
    /// The cached profiles and the generation they belong to.
    fn snapshot(&self) -> (u64, Option<Vec<KnownNode>>) {
        let state = self.state.lock();
        (state.generation, state.profiles.clone())
    }

    /// Keeps `profiles` unless a write invalidated the cache after the fetch read its generation.
    fn store(&self, generation: u64, profiles: Vec<KnownNode>) {
        let mut state = self.state.lock();
        if state.generation == generation {
            state.profiles = Some(profiles);
        }
    }

    /// Drops the cached profiles and advances the generation so that fetches already in flight do not restore them.
    fn invalidate(&self) {
        let mut state = self.state.lock();
        state.generation = state.generation.wrapping_add(1);
        state.profiles = None;
    }
}

pub struct NodeFinderRepo {
    db: Arc<SqlitePool>,
    clock: Arc<dyn Clock + Send + Sync>,
    cache: ProfileCache,
}

impl NodeFinderRepo {
    pub async fn new(state_dir: &str, clock: Arc<dyn Clock + Send + Sync>) -> Result<Self> {
        let path = Path::new(state_dir).join("sqlite.db");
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

        Ok(Self {
            db,
            clock,
            cache: ProfileCache::default(),
        })
    }

    async fn migrate(db: &SqlitePool) -> Result<()> {
        let requests = vec![MigrationRequest {
            name: "2024-03-19_init".to_string(),
            queries: r#"
CREATE TABLE IF NOT EXISTS node_profiles (
    node_id BLOB NOT NULL PRIMARY KEY,
    value TEXT NOT NULL,
    profile_updated_time INTEGER NOT NULL,
    last_seen INTEGER NOT NULL,
    fail_count INTEGER NOT NULL,
    last_attempt INTEGER NOT NULL,
    created_time TIMESTAMP NOT NULL,
    updated_time TIMESTAMP NOT NULL
);
"#
            .to_string(),
        }];

        SqliteMigrator::migrate(db, requests).await?;

        Ok(())
    }

    /// The known nodes, ordered by when they were last seen.
    ///
    /// The parsed profiles are kept until the next write, because every cycle reads them and verifying the signature again each time costs more than the query.
    pub async fn fetch_node_profiles(&self) -> Result<Vec<KnownNode>> {
        let (generation, cached) = self.cache.snapshot();
        if let Some(cached) = cached {
            return Ok(cached);
        }

        let res: Vec<(String, i64, i64, i64)> = sqlx::query_as(
            r#"
SELECT value, last_seen, fail_count, last_attempt
    FROM node_profiles
    ORDER BY last_seen DESC, updated_time DESC
"#,
        )
        .fetch_all(self.db.as_ref())
        .await?;

        let known: Vec<KnownNode> = res
            .into_iter()
            .filter_map(|(value, last_seen, fail_count, last_attempt)| match NodeProfile::from_str(value.as_str()) {
                Ok(profile) => Some(KnownNode {
                    profile,
                    last_seen,
                    fail_count,
                    last_attempt,
                }),
                Err(error) => {
                    warn!(error_message = error.to_string(), "skipping invalid stored node profile; keeping database row");
                    None
                }
            })
            .collect();

        self.cache.store(generation, known.clone());

        Ok(known)
    }

    /// node ID ごとに 1 行だけ保持し、`NodeProfile::updated_time` が新しいものだけで置き換える。
    /// 受信しただけでは到達可能と分からないため、`last_seen` と `fail_count` は変えない（新規行は未到達の 0）
    pub async fn insert_or_update_node_profiles(&self, items: &[&NodeProfile]) -> Result<()> {
        const CHUNK_SIZE: i64 = 100;

        for chunk in items.chunks(CHUNK_SIZE as usize) {
            let mut query_builder: QueryBuilder<sqlx::Sqlite> = QueryBuilder::new(
                r#"
INSERT INTO node_profiles (node_id, value, profile_updated_time, last_seen, fail_count, last_attempt, created_time, updated_time)
"#,
            );

            let now = StoredTimestamp::from(self.clock.now());
            let rows: Vec<(Vec<u8>, String, i64)> = chunk.iter().map(|v| Ok((v.id().to_vec(), v.to_uri()?, v.updated_time()))).collect::<Result<_>>()?;

            query_builder.push_values(rows, |mut b, (node_id, value, profile_updated_time)| {
                b.push_bind(node_id);
                b.push_bind(value);
                b.push_bind(profile_updated_time);
                // 受信しただけでは到達可能と分からないので、未到達として 0 で入れる
                b.push_bind(0);
                b.push_bind(0);
                b.push_bind(0);
                b.push_bind(now);
                b.push_bind(now);
            });
            query_builder.push(
                r#"
ON CONFLICT (node_id) DO UPDATE SET
    value = excluded.value,
    profile_updated_time = excluded.profile_updated_time,
    updated_time = excluded.updated_time
    WHERE excluded.profile_updated_time > node_profiles.profile_updated_time
"#,
            );
            query_builder.build().execute(self.db.as_ref()).await?;
        }

        self.cache.invalidate();

        Ok(())
    }

    /// Records that a node was reached, which clears its failure count.
    pub async fn mark_reachable(&self, node_id: &[u8]) -> Result<()> {
        let now = self.clock.now().as_second();
        sqlx::query(
            r#"
UPDATE node_profiles
    SET last_seen = ?, fail_count = 0, last_attempt = ?
    WHERE node_id = ?
"#,
        )
        .bind(now)
        .bind(now)
        .bind(node_id)
        .execute(self.db.as_ref())
        .await?;

        self.cache.invalidate();

        Ok(())
    }

    /// Records that a dial to a node failed, which lengthens the wait before the next one.
    pub async fn mark_unreachable(&self, node_id: &[u8]) -> Result<()> {
        let now = self.clock.now().as_second();
        sqlx::query(
            r#"
UPDATE node_profiles
    SET fail_count = fail_count + 1, last_attempt = ?
    WHERE node_id = ?
"#,
        )
        .bind(now)
        .bind(node_id)
        .execute(self.db.as_ref())
        .await?;

        self.cache.invalidate();

        Ok(())
    }

    /// Deletes the nodes seen longest ago until at most `limit` rows remain.
    pub async fn shrink(&self, limit: usize) -> Result<()> {
        let total: i64 = sqlx::query_scalar(
            r#"
SELECT COUNT(1)
    FROM node_profiles
"#,
        )
        .fetch_one(self.db.as_ref())
        .await?;

        let count_to_delete = total - limit as i64;

        if count_to_delete > 0 {
            sqlx::query(
                r#"
DELETE FROM node_profiles
    WHERE rowid IN (
        SELECT rowid FROM node_profiles
        ORDER BY last_seen ASC, rowid ASC
        LIMIT ?
    )
"#,
            )
            .bind(count_to_delete)
            .execute(self.db.as_ref())
            .await?;

            self.cache.invalidate();
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use jiff::Timestamp;
    use testresult::TestResult;

    use omnius_core_base::clock::{Clock as _, FakeClockUtc};
    use omnius_core_omnikit::{
        generated::omni_sign::{OmniSignType, OmniSigner},
        model::omni_addr::OmniAddr,
    };

    use crate::{
        model::NodeProfile,
        protocol::{MessageCodec as _, node_profile::NodeProfileCodec},
        test_support::TestNodeProfile,
    };

    use super::NodeFinderRepo;

    async fn create_repo() -> TestResult<(tempfile::TempDir, Arc<FakeClockUtc>, NodeFinderRepo)> {
        let dir = tempfile::tempdir()?;
        let clock = Arc::new(FakeClockUtc::new("2000-01-01T00:00:00Z".parse::<Timestamp>()?));
        let repo = NodeFinderRepo::new(dir.path().to_str().unwrap(), clock.clone()).await?;
        Ok((dir, clock, repo))
    }

    // Concurrency: a fetch that raced a write must not put its stale result back into the cache.
    #[test]
    fn a_fetch_that_raced_a_write_is_not_cached() -> TestResult {
        use super::{KnownNode, ProfileCache};

        let cache = ProfileCache::default();
        let known = KnownNode {
            profile: TestNodeProfile::random(vec![OmniAddr::new("test")]),
            last_seen: 0,
            fail_count: 0,
            last_attempt: 0,
        };

        let (generation, cached) = cache.snapshot();
        assert!(cached.is_none());
        cache.store(generation, vec![known.clone()]);
        assert_eq!(cache.snapshot().1, Some(vec![known.clone()]), "a fetch without a write is cached");

        let (generation, cached) = cache.snapshot();
        assert!(cached.is_some());
        cache.invalidate();
        cache.store(generation, vec![known]);
        assert!(cache.snapshot().1.is_none(), "a fetch that raced a write does not restore the cache");
        Ok(())
    }

    // Data loss: a write that is not durable is lost only in a power failure, so the test reads the settings of the connections.
    #[tokio::test]
    async fn connections_use_durable_pragmas() -> TestResult {
        let (_dir, _, repo) = create_repo().await?;
        // The connections are held at the same time, so the pool opens new connections as well.
        let mut connections = Vec::new();
        for _ in 0..3 {
            connections.push(repo.db.acquire().await?);
        }
        for connection in &mut connections {
            let mode: String = sqlx::query_scalar("PRAGMA journal_mode").fetch_one(&mut **connection).await?;
            let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous").fetch_one(&mut **connection).await?;
            assert_eq!(mode, "wal");
            assert_eq!(synchronous, 2);
            #[cfg(target_os = "macos")]
            {
                let fullfsync: i64 = sqlx::query_scalar("PRAGMA fullfsync").fetch_one(&mut **connection).await?;
                assert_eq!(fullfsync, 1);
            }
        }
        Ok(())
    }

    // Data loss: a stored row that cannot be read is skipped, but it must not be deleted.
    #[tokio::test]
    async fn invalid_stored_profiles_are_skipped_without_deleting_rows() -> TestResult {
        use crate::{generated::axus::model as wire, protocol::uri::UriConverter};
        let (_dir, _, repo) = create_repo().await?;
        let valid = TestNodeProfile::random(vec![OmniAddr::new("addr")]);
        repo.insert_or_update_node_profiles(&[&valid]).await?;

        let unsigned = UriConverter::encode(
            "node",
            &wire::NodeProfileSigningPayload {
                public_key: vec![2; 32],
                addrs: vec![],
                updated_time: 0,
            },
        )?;
        let forged = UriConverter::encode(
            "node",
            &wire::NodeProfile {
                signature: vec![0; 64],
                ..NodeProfileCodec::to_wire(&TestNodeProfile::random(vec![]))
            },
        )?;
        for (node_id, uri) in [(vec![2u8], unsigned), (vec![3u8], forged)] {
            sqlx::query(
                "INSERT INTO node_profiles (node_id, value, profile_updated_time, last_seen, fail_count, last_attempt, created_time, updated_time) VALUES (?, ?, 0, 0, 0, 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .bind(node_id)
            .bind(uri)
            .execute(repo.db.as_ref())
            .await?;
        }
        assert_eq!(repo.fetch_node_profiles().await?.into_iter().map(|known| known.profile).collect::<Vec<_>>(), vec![valid]);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM node_profiles").fetch_one(repo.db.as_ref()).await?;
        assert_eq!(count, 3);
        Ok(())
    }

    #[tokio::test]
    async fn only_a_newer_profile_replaces_the_stored_profile_of_the_same_node() -> TestResult {
        let (_dir, _, repo) = create_repo().await?;
        let signer = OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?;
        let at = |seconds: i64| Timestamp::from_second(seconds).unwrap();
        let first = NodeProfile::sign(&signer, vec![OmniAddr::new("first")], at(100))?;
        let newer = NodeProfile::sign(&signer, vec![OmniAddr::new("newer")], at(200))?;
        let older = NodeProfile::sign(&signer, vec![OmniAddr::new("older")], at(150))?;
        let same_time = NodeProfile::sign(&signer, vec![OmniAddr::new("same-time")], at(200))?;
        let other = TestNodeProfile::random(vec![OmniAddr::new("other")]);

        repo.insert_or_update_node_profiles(&[&first, &other]).await?;
        repo.mark_reachable(first.id()).await?;
        repo.insert_or_update_node_profiles(&[&newer]).await?;
        repo.insert_or_update_node_profiles(&[&older, &same_time]).await?;

        let stored: Vec<NodeProfile> = repo.fetch_node_profiles().await?.into_iter().map(|known| known.profile).collect();
        assert_eq!(stored, vec![newer, other]);
        Ok(())
    }

    #[tokio::test]
    async fn the_node_reached_longest_ago_is_evicted_first_and_a_gossiped_one_before_it() -> TestResult {
        let (_dir, clock, repo) = create_repo().await?;
        let profiles: Vec<NodeProfile> = (0..3).map(|_| TestNodeProfile::random(vec![OmniAddr::new("test")])).collect();
        repo.insert_or_update_node_profiles(&[&profiles[0], &profiles[1]]).await?;

        // The nodes are reached in an order that differs from the order of insertion.
        for i in [1, 0] {
            repo.mark_reachable(profiles[i].id()).await?;
            clock.advance(std::time::Duration::from_secs(10));
        }
        // The last one is only heard of.
        repo.insert_or_update_node_profiles(&[&profiles[2]]).await?;

        for (count, expected) in [(2, vec![&profiles[0], &profiles[1]]), (1, vec![&profiles[0]])] {
            repo.shrink(count).await?;
            let stored: Vec<NodeProfile> = repo.fetch_node_profiles().await?.into_iter().map(|known| known.profile).collect();
            assert_eq!(stored.iter().collect::<Vec<_>>(), expected, "{count}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_dial_delays_the_next_attempt() -> TestResult {
        let (_dir, clock, repo) = create_repo().await?;
        let profile = TestNodeProfile::random(vec![OmniAddr::new("test")]);
        repo.insert_or_update_node_profiles(&[&profile]).await?;

        let known = repo.fetch_node_profiles().await?.remove(0);
        assert!(known.is_due(clock.now()));

        repo.mark_unreachable(profile.id()).await?;
        let known = repo.fetch_node_profiles().await?.remove(0);
        assert!(!known.is_due(clock.now()), "the first failure waits before the next dial");

        clock.advance(super::KnownNode::MIN_RETRY);
        let known = repo.fetch_node_profiles().await?.remove(0);
        assert!(known.is_due(clock.now()));

        repo.mark_unreachable(profile.id()).await?;
        clock.advance(super::KnownNode::MIN_RETRY);
        let known = repo.fetch_node_profiles().await?.remove(0);
        assert!(!known.is_due(clock.now()), "the second failure waits twice as long");

        repo.mark_reachable(profile.id()).await?;
        let known = repo.fetch_node_profiles().await?.remove(0);
        assert!(known.is_due(clock.now()), "reaching the node clears the failure count");
        assert_eq!(known.fail_count, 0);
        Ok(())
    }
}
