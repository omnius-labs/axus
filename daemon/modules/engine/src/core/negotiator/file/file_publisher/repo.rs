use std::{collections::HashSet, path::Path, str::FromStr as _, sync::Arc};

use jiff::Timestamp;
use sqlx::{QueryBuilder, sqlite::SqlitePool};

use omnius_core_base::clock::Clock;
use omnius_core_migration::sqlite::{MigrationRequest, SqliteMigrator};
use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::StoredTimestamp;
use crate::core::negotiator::file::model::PublishedUncommittedFileStatus;

use super::*;

#[allow(unused)]
pub struct FilePublisherRepo {
    db: Arc<SqlitePool>,
    clock: Arc<dyn Clock + Send + Sync>,
    // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
    #[cfg(test)]
    commit_pause: parking_lot::Mutex<Option<(bool, Arc<tokio::sync::Notify>)>>,
    // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
    #[cfg(test)]
    fail_after_commit: std::sync::atomic::AtomicBool,
}

#[allow(unused)]
impl FilePublisherRepo {
    pub async fn new<P: AsRef<Path>>(state_dir: P, clock: Arc<dyn Clock + Send + Sync>) -> Result<Self> {
        let path = state_dir.as_ref().join("sqlite.db");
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
        Self::migrate(&db).await?;

        Ok(Self {
            db,
            clock,
            // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
            #[cfg(test)]
            commit_pause: parking_lot::Mutex::new(None),
            // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
            #[cfg(test)]
            fail_after_commit: std::sync::atomic::AtomicBool::new(false),
        })
    }

    async fn migrate(db: &SqlitePool) -> Result<()> {
        let requests = vec![
            MigrationRequest {
                name: "2024-06-23_init".to_string(),
                queries: r#"
-- committed
CREATE TABLE IF NOT EXISTS committed_files (
    root_hash TEXT NOT NULL,
    file_name TEXT NOT NULL,
    block_size INTEGER NOT NULL,
    attrs TEXT,
    created_at TIMESTAMP NOT NULL,
    updated_at TIMESTAMP NOT NULL,
    PRIMARY KEY (root_hash, file_name)
);
CREATE TABLE IF NOT EXISTS committed_blocks (
    root_hash TEXT NOT NULL,
    block_hash TEXT NOT NULL,
    rank INTEGER NOT NULL,
    `index` INTEGER NOT NULL,
    PRIMARY KEY (root_hash, block_hash, rank, `index`)
);
CREATE INDEX IF NOT EXISTS index_root_hash_rank_index_for_committed_blocks ON committed_blocks (root_hash, rank ASC, `index` ASC);

-- uncommitted
CREATE TABLE IF NOT EXISTS uncommitted_files (
    id TEXT NOT NULL PRIMARY KEY,
    file_path TEXT NOT NULL,
    file_name TEXT NOT NULL,
    block_size INTEGER NOT NULL,
    attrs TEXT,
    priority INTEGER NOT NULL,
    status TEXT NOT NULL,
    failed_reason TEXT,
    created_at TIMESTAMP NOT NULL,
    updated_at TIMESTAMP NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS unique_index_file_path_file_name_for_uncommitted_files ON uncommitted_files (file_path, file_name);
CREATE TABLE IF NOT EXISTS uncommitted_blocks (
    file_id TEXT NOT NULL,
    block_hash TEXT NOT NULL,
    rank INTEGER NOT NULL,
    `index` INTEGER NOT NULL,
    PRIMARY KEY (file_id, block_hash, rank, `index`)
);
CREATE INDEX IF NOT EXISTS index_file_id_rank_index_for_uncommitted_blocks ON uncommitted_blocks (file_id, rank ASC, `index` ASC);
"#
                .to_string(),
            },
            MigrationRequest {
                name: "2026-11-06_publication".to_string(),
                queries: r#"
ALTER TABLE uncommitted_files ADD COLUMN size INTEGER;
ALTER TABLE uncommitted_files ADD COLUMN received_bytes INTEGER NOT NULL DEFAULT 0;
ALTER TABLE uncommitted_files ADD COLUMN source_owned INTEGER NOT NULL DEFAULT 0;
ALTER TABLE uncommitted_files ADD COLUMN source_modified_at INTEGER;
CREATE TABLE IF NOT EXISTS publication_records (
    publication_id TEXT NOT NULL PRIMARY KEY,
    root_hash TEXT NOT NULL,
    file_name TEXT NOT NULL,
    size INTEGER NOT NULL DEFAULT 0,
    created_at TIMESTAMP NOT NULL,
    updated_at TIMESTAMP NOT NULL
);
CREATE INDEX IF NOT EXISTS index_root_hash_file_name_for_publication_records ON publication_records (root_hash, file_name);
"#
                .to_string(),
            },
        ];

        SqliteMigrator::migrate(db, requests).await?;

        Ok(())
    }

    pub async fn replace_failed_file(&self, old_id: &str, file: &PublishedUncommittedFile) -> Result<bool> {
        let mut tx = self.db.begin().await?;
        let deleted = sqlx::query("DELETE FROM uncommitted_files WHERE id = ? AND status = 'Failed'")
            .bind(old_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if deleted == 0 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM uncommitted_blocks WHERE file_id = ?").bind(old_id).execute(&mut *tx).await?;
        let row = PublishedUncommittedFileRow::from(file)?;
        sqlx::query(
            r#"
INSERT INTO uncommitted_files (id, file_path, file_name, size, received_bytes, block_size, attrs, source_owned, source_modified_at, priority, status, failed_reason, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
"#,
        )
        .bind(row.id)
        .bind(row.file_path)
        .bind(row.file_name)
        .bind(row.size)
        .bind(row.received_bytes)
        .bind(row.block_size)
        .bind(row.attrs)
        .bind(row.source_owned)
        .bind(row.source_modified_at)
        .bind(row.priority)
        .bind(row.status)
        .bind(row.failed_reason)
        .bind(row.created_at)
        .bind(row.updated_at)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(true)
    }

    pub async fn get_block_references(&self) -> Result<(HashSet<String>, HashSet<String>)> {
        let mut tx = self.db.begin().await?;
        let roots: Vec<String> = sqlx::query_scalar("SELECT DISTINCT root_hash FROM committed_files").fetch_all(&mut *tx).await?;
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM uncommitted_files WHERE status IN ('Receiving', 'Pending', 'Processing')")
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok((roots.into_iter().collect(), ids.into_iter().collect()))
    }

    // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
    #[cfg(test)]
    pub(super) fn test_db(&self) -> &SqlitePool {
        &self.db
    }

    // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
    #[cfg(test)]
    pub(super) fn pause_commit(&self, after_commit: bool) -> Arc<tokio::sync::Notify> {
        let reached = Arc::new(tokio::sync::Notify::new());
        *self.commit_pause.lock() = Some((after_commit, reached.clone()));
        reached
    }

    // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
    #[cfg(test)]
    async fn interrupt_commit(&self, after_commit: bool) {
        let reached = {
            let mut pause = self.commit_pause.lock();
            if pause.as_ref().is_some_and(|(after, _)| *after == after_commit) {
                pause.take().map(|(_, reached)| reached)
            } else {
                None
            }
        };
        if let Some(reached) = reached {
            reached.notify_one();
            std::future::pending::<()>().await;
        }
    }

    // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
    #[cfg(test)]
    pub(super) fn fail_after_commit(&self) {
        self.fail_after_commit.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub async fn recover(&self) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("DELETE FROM uncommitted_blocks").execute(&mut *tx).await?;
        sqlx::query("UPDATE uncommitted_files SET status = 'Pending', updated_at = ? WHERE status = 'Processing'")
            .bind(StoredTimestamp::from(self.clock.now()))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn reconcile_receiving(&self) -> Result<Vec<PublishedUncommittedFile>> {
        let files = self.get_uncommitted_files().await?;
        let mut receiving = Vec::new();
        for mut file in files {
            if file.status != PublishedUncommittedFileStatus::Receiving {
                continue;
            }
            match tokio::fs::metadata(&file.file_path).await {
                Ok(metadata) => {
                    let length = i64::try_from(metadata.len()).unwrap_or(i64::MAX);
                    let next = length.min(file.size.unwrap_or(length)).max(0);
                    if next != file.received_bytes {
                        sqlx::query("UPDATE uncommitted_files SET received_bytes = ?, updated_at = ? WHERE id = ? AND status = 'Receiving'")
                            .bind(next)
                            .bind(StoredTimestamp::from(self.clock.now()))
                            .bind(&file.id)
                            .execute(self.db.as_ref())
                            .await?;
                        file.received_bytes = next;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    sqlx::query("DELETE FROM uncommitted_files WHERE id = ? AND status = 'Receiving'")
                        .bind(&file.id)
                        .execute(self.db.as_ref())
                        .await?;
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            receiving.push(file);
        }
        Ok(receiving)
    }

    pub async fn remove_committed_file(&self, root_hash: &OmniHash, file_name: &str) -> Result<()> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM committed_files WHERE root_hash = ? AND file_name = ?")
            .bind(root_hash.to_string())
            .bind(file_name)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM publication_records WHERE root_hash = ? AND file_name = ?")
            .bind(root_hash.to_string())
            .bind(file_name)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM committed_blocks WHERE root_hash = ? AND NOT EXISTS (SELECT 1 FROM committed_files WHERE root_hash = ?)")
            .bind(root_hash.to_string())
            .bind(root_hash.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn contains_committed_file(&self, root_hash: &OmniHash) -> Result<bool> {
        let (res,): (i64,) = sqlx::query_as(
            r#"
SELECT COUNT(1)
    FROM committed_files
    WHERE root_hash = ?
    LIMIT 1
"#,
        )
        .bind(root_hash.to_string())
        .fetch_one(self.db.as_ref())
        .await?;

        Ok(res > 0)
    }

    pub async fn get_committed_files(&self) -> Result<Vec<PublishedCommittedFile>> {
        let res: Vec<PublishedCommittedFileRow> = sqlx::query_as(
            r#"
SELECT root_hash, file_name, block_size, attrs, created_at, updated_at
    FROM committed_files
"#,
        )
        .fetch_all(self.db.as_ref())
        .await?;

        let res: Vec<PublishedCommittedFile> = res.into_iter().filter_map(|r| r.into().ok()).collect();
        Ok(res)
    }

    pub async fn find_committed_file_by_root_hash(&self, root_hash: &OmniHash) -> Result<Option<PublishedCommittedFile>> {
        let res: Option<PublishedCommittedFileRow> = sqlx::query_as(
            r#"
SELECT root_hash, file_name, block_size, attrs, created_at, updated_at
    FROM committed_files
    WHERE root_hash = ?
"#,
        )
        .bind(root_hash.to_string())
        .fetch_optional(self.db.as_ref())
        .await?;

        res.map(|r| r.into()).transpose()
    }

    pub async fn find_committed_file(&self, root_hash: &OmniHash, file_name: &str) -> Result<Option<PublishedCommittedFile>> {
        let res: Option<PublishedCommittedFileRow> = sqlx::query_as(
            r#"
SELECT root_hash, file_name, block_size, attrs, created_at, updated_at
    FROM committed_files
    WHERE root_hash = ? AND file_name = ?
"#,
        )
        .bind(root_hash.to_string())
        .bind(file_name)
        .fetch_optional(self.db.as_ref())
        .await?;

        res.map(|r| r.into()).transpose()
    }

    pub async fn insert_committed_file(&self, item: &PublishedCommittedFile) -> Result<()> {
        let row = PublishedCommittedFileRow::from(item)?;
        sqlx::query(
            r#"
INSERT INTO committed_files (root_hash, file_name, block_size, attrs, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING
"#,
        )
        .bind(row.root_hash)
        .bind(row.file_name)
        .bind(row.block_size)
        .bind(row.attrs)
        .bind(row.created_at)
        .bind(row.updated_at)
        .execute(self.db.as_ref())
        .await?;

        Ok(())
    }

    /// Which of the hashes belong to a committed file, in one query.
    pub async fn contains_committed_blocks(&self, root_hash: &OmniHash, block_hashes: &[OmniHash]) -> Result<Vec<bool>> {
        if block_hashes.is_empty() {
            return Ok(Vec::new());
        }
        let mut builder: QueryBuilder<sqlx::Sqlite> = QueryBuilder::new("SELECT block_hash FROM committed_blocks WHERE root_hash = ");
        builder.push_bind(root_hash.to_string());
        builder.push(" AND block_hash IN (");
        {
            let mut separated = builder.separated(", ");
            for block_hash in block_hashes {
                separated.push_bind(block_hash.to_string());
            }
            separated.push_unseparated(")");
        }
        let rows: Vec<(String,)> = builder.build_query_as().fetch_all(self.db.as_ref()).await?;
        let found: HashSet<String> = rows.into_iter().map(|(hash,)| hash).collect();
        Ok(block_hashes.iter().map(|block_hash| found.contains(&block_hash.to_string())).collect())
    }

    pub async fn contains_committed_block(&self, root_hash: &OmniHash, block_hash: &OmniHash) -> Result<bool> {
        let (res,): (i64,) = sqlx::query_as(
            r#"
SELECT COUNT(1)
    FROM committed_blocks
    WHERE root_hash = ? AND block_hash = ?
    LIMIT 1
"#,
        )
        .bind(root_hash.to_string())
        .bind(block_hash.to_string())
        .fetch_one(self.db.as_ref())
        .await?;

        Ok(res > 0)
    }

    async fn insert_publication_record(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>, publication_id: &str, file: &PublishedCommittedFile, size: i64) -> Result<()> {
        sqlx::query(
            r#"
INSERT INTO publication_records (publication_id, root_hash, file_name, size, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?)
    ON CONFLICT(publication_id) DO UPDATE SET
        root_hash = excluded.root_hash,
        file_name = excluded.file_name,
        size = excluded.size,
        updated_at = excluded.updated_at
"#,
        )
        .bind(publication_id)
        .bind(file.root_hash.to_string())
        .bind(&file.file_name)
        .bind(size)
        .bind(StoredTimestamp::from(file.created_at))
        .bind(StoredTimestamp::from(file.updated_at))
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub async fn commit_file_with_blocks(&self, file: &PublishedCommittedFile, blocks: &[PublishedCommittedBlock], uncommitted_file_id: &str, size: i64) -> Result<()> {
        let mut tx = self.db.begin().await?;

        let row = PublishedCommittedFileRow::from(file)?;
        sqlx::query(
            r#"
INSERT INTO committed_files (root_hash, file_name, block_size, attrs, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING
"#,
        )
        .bind(row.root_hash)
        .bind(row.file_name)
        .bind(row.block_size)
        .bind(row.attrs)
        .bind(row.created_at)
        .bind(row.updated_at)
        .execute(&mut *tx)
        .await?;

        const CHUNK_SIZE: i64 = 100;

        for chunk in blocks.chunks(CHUNK_SIZE as usize) {
            let mut query_builder: QueryBuilder<sqlx::Sqlite> = QueryBuilder::new(
                r#"
INSERT INTO committed_blocks (root_hash, block_hash, rank, `index`)
"#,
            );

            let rows: Vec<PublishedCommittedBlockRow> = chunk.iter().filter_map(|item| PublishedCommittedBlockRow::from(item).ok()).collect();

            query_builder.push_values(rows, |mut b, row| {
                b.push_bind(row.root_hash);
                b.push_bind(row.block_hash);
                b.push_bind(row.rank);
                b.push_bind(row.index);
            });
            query_builder.push(" ON CONFLICT DO NOTHING");
            query_builder.build().execute(&mut *tx).await?;
        }

        Self::insert_publication_record(&mut tx, uncommitted_file_id, file, size).await?;

        sqlx::query(
            r#"
DELETE FROM uncommitted_files
    WHERE id = ?
"#,
        )
        .bind(uncommitted_file_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
DELETE FROM uncommitted_blocks
    WHERE file_id = ?
"#,
        )
        .bind(uncommitted_file_id)
        .execute(&mut *tx)
        .await?;

        // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
        #[cfg(test)]
        self.interrupt_commit(false).await;
        tx.commit().await?;
        // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
        #[cfg(test)]
        {
            self.interrupt_commit(true).await;
            if self.fail_after_commit.swap(false, std::sync::atomic::Ordering::Relaxed) {
                return Err(Error::new(ErrorKind::IoError).with_message("injected error after SQLite commit"));
            }
        }

        Ok(())
    }

    pub async fn commit_file_without_blocks(&self, file: &PublishedCommittedFile, uncommitted_file_id: &str, size: i64) -> Result<()> {
        let mut tx = self.db.begin().await?;

        let row = PublishedCommittedFileRow::from(file)?;
        sqlx::query(
            r#"
INSERT INTO committed_files (root_hash, file_name, block_size, attrs, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING
"#,
        )
        .bind(row.root_hash)
        .bind(row.file_name)
        .bind(row.block_size)
        .bind(row.attrs)
        .bind(row.created_at)
        .bind(row.updated_at)
        .execute(&mut *tx)
        .await?;

        Self::insert_publication_record(&mut tx, uncommitted_file_id, file, size).await?;

        sqlx::query(
            r#"
DELETE FROM uncommitted_files
    WHERE id = ?
"#,
        )
        .bind(uncommitted_file_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
DELETE FROM uncommitted_blocks
    WHERE file_id = ?
"#,
        )
        .bind(uncommitted_file_id)
        .execute(&mut *tx)
        .await?;

        // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
        #[cfg(test)]
        self.interrupt_commit(false).await;
        tx.commit().await?;
        // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
        #[cfg(test)]
        {
            self.interrupt_commit(true).await;
            if self.fail_after_commit.swap(false, std::sync::atomic::Ordering::Relaxed) {
                return Err(Error::new(ErrorKind::IoError).with_message("injected error after SQLite commit"));
            }
        }

        Ok(())
    }

    pub async fn contains_uncommitted_file(&self, id: &str) -> Result<bool> {
        let (res,): (i64,) = sqlx::query_as(
            r#"
SELECT COUNT(1)
    FROM uncommitted_files
    WHERE id = ?
    LIMIT 1
"#,
        )
        .bind(id)
        .fetch_one(self.db.as_ref())
        .await?;

        Ok(res > 0)
    }

    pub async fn get_uncommitted_files(&self) -> Result<Vec<PublishedUncommittedFile>> {
        let res: Vec<PublishedUncommittedFileRow> = sqlx::query_as(
            r#"
SELECT id, file_path, file_name, size, received_bytes, block_size, attrs, source_owned, source_modified_at, priority, status, failed_reason, created_at, updated_at
    FROM uncommitted_files
"#,
        )
        .fetch_all(self.db.as_ref())
        .await?;

        let res: Vec<PublishedUncommittedFile> = res.into_iter().filter_map(|r| r.into().ok()).collect();
        Ok(res)
    }

    pub async fn find_uncommitted_file_by_encoding_next(&self) -> Result<Option<PublishedUncommittedFile>> {
        let res: Option<PublishedUncommittedFileRow> = sqlx::query_as(
            r#"
SELECT id, file_path, file_name, size, received_bytes, block_size, attrs, source_owned, source_modified_at, priority, status, failed_reason, created_at, updated_at
    FROM uncommitted_files
    WHERE status = 'Pending'
    ORDER BY priority ASC, created_at ASC
    LIMIT 1
"#,
        )
        .fetch_optional(self.db.as_ref())
        .await?;

        res.map(|r| r.into()).transpose()
    }

    pub async fn find_uncommitted_file_by_id(&self, id: &str) -> Result<Option<PublishedUncommittedFile>> {
        let res: Option<PublishedUncommittedFileRow> = sqlx::query_as(
            r#"
SELECT id, file_path, file_name, size, received_bytes, block_size, attrs, source_owned, source_modified_at, priority, status, failed_reason, created_at, updated_at
    FROM uncommitted_files
    WHERE id = ?
"#,
        )
        .bind(id)
        .fetch_optional(self.db.as_ref())
        .await?;

        res.map(|r| r.into()).transpose()
    }

    pub async fn insert_uncommitted_file(&self, item: &PublishedUncommittedFile) -> Result<()> {
        let row = PublishedUncommittedFileRow::from(item)?;
        sqlx::query(
            r#"
INSERT INTO uncommitted_files (id, file_path, file_name, size, received_bytes, block_size, attrs, source_owned, source_modified_at, priority, status, failed_reason, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
"#,
        )
        .bind(row.id)
        .bind(row.file_path)
        .bind(row.file_name)
        .bind(row.size)
        .bind(row.received_bytes)
        .bind(row.block_size)
        .bind(row.attrs)
        .bind(row.source_owned)
        .bind(row.source_modified_at)
        .bind(row.priority)
        .bind(row.status)
        .bind(row.failed_reason)
        .bind(row.created_at)
        .bind(row.updated_at)
        .execute(self.db.as_ref())
        .await?;

        Ok(())
    }

    pub async fn update_uncommitted_file_status(&self, id: &str, expected: &PublishedUncommittedFileStatus, status: &PublishedUncommittedFileStatus) -> Result<bool> {
        let changed = sqlx::query(
            r#"
UPDATE uncommitted_files
    SET status = ?, updated_at = ?
    WHERE id = ? AND status = ?
"#,
        )
        .bind(status)
        .bind(StoredTimestamp::from(self.clock.now()))
        .bind(id)
        .bind(expected)
        .execute(self.db.as_ref())
        .await?
        .rows_affected()
            != 0;

        Ok(changed)
    }

    pub async fn update_uncommitted_file_as_failed(&self, id: &str, reason: &str) -> Result<()> {
        sqlx::query(
            r#"
UPDATE uncommitted_files
    SET status = ?, failed_reason = ?, updated_at = ?
    WHERE id = ? AND status = 'Processing'
"#,
        )
        .bind(PublishedUncommittedFileStatus::Failed)
        .bind(reason)
        .bind(StoredTimestamp::from(self.clock.now()))
        .bind(id)
        .execute(self.db.as_ref())
        .await?;

        Ok(())
    }

    pub async fn delete_uncommitted_file(&self, id: &str) -> Result<()> {
        let mut tx = self.db.begin().await?;

        sqlx::query(
            r#"
DELETE FROM uncommitted_files
    WHERE id = ?
"#,
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
DELETE FROM uncommitted_blocks
    WHERE file_id = ?
"#,
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(())
    }

    pub async fn update_received_bytes(&self, id: &str, expected: i64, next: i64) -> Result<bool> {
        let changed = sqlx::query(
            r#"
UPDATE uncommitted_files
    SET received_bytes = ?, updated_at = ?
    WHERE id = ? AND status = 'Receiving' AND received_bytes = ?
"#,
        )
        .bind(next)
        .bind(StoredTimestamp::from(self.clock.now()))
        .bind(id)
        .bind(expected)
        .execute(self.db.as_ref())
        .await?
        .rows_affected()
            != 0;
        Ok(changed)
    }

    pub async fn complete_receiving(&self, id: &str) -> Result<bool> {
        let changed = sqlx::query(
            r#"
UPDATE uncommitted_files
    SET status = 'Pending', updated_at = ?
    WHERE id = ? AND status = 'Receiving' AND size IS NOT NULL AND received_bytes >= size
"#,
        )
        .bind(StoredTimestamp::from(self.clock.now()))
        .bind(id)
        .execute(self.db.as_ref())
        .await?
        .rows_affected()
            != 0;
        Ok(changed)
    }

    pub async fn mark_canceled(&self, id: &str) -> Result<bool> {
        let changed = sqlx::query(
            r#"
UPDATE uncommitted_files
    SET status = 'Canceled', updated_at = ?
    WHERE id = ? AND status IN ('Receiving', 'Pending', 'Processing')
"#,
        )
        .bind(StoredTimestamp::from(self.clock.now()))
        .bind(id)
        .execute(self.db.as_ref())
        .await?
        .rows_affected()
            != 0;
        Ok(changed)
    }

    pub async fn find_publication_record(&self, publication_id: &str) -> Result<Option<PublicationRecord>> {
        let row: Option<PublicationRecordRow> = sqlx::query_as(
            r#"
SELECT publication_id, root_hash, file_name, size, created_at, updated_at
    FROM publication_records
    WHERE publication_id = ?
"#,
        )
        .bind(publication_id)
        .fetch_optional(self.db.as_ref())
        .await?;
        row.map(|row| row.into()).transpose()
    }

    pub async fn get_publication_records(&self) -> Result<Vec<PublicationRecord>> {
        let rows: Vec<PublicationRecordRow> = sqlx::query_as(
            r#"
SELECT publication_id, root_hash, file_name, size, created_at, updated_at
    FROM publication_records
    ORDER BY created_at ASC
"#,
        )
        .fetch_all(self.db.as_ref())
        .await?;
        rows.into_iter().map(|row| row.into()).collect()
    }

    pub async fn delete_publication_record(&self, publication_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM publication_records WHERE publication_id = ?")
            .bind(publication_id)
            .execute(self.db.as_ref())
            .await?;
        Ok(())
    }

    pub async fn count_publication_records(&self, root_hash: &OmniHash, file_name: &str) -> Result<i64> {
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(1) FROM publication_records WHERE root_hash = ? AND file_name = ?")
            .bind(root_hash.to_string())
            .bind(file_name)
            .fetch_one(self.db.as_ref())
            .await?;
        Ok(count)
    }

    pub async fn contains_uncommitted_block(&self, file_id: &str, block_hash: &OmniHash) -> Result<bool> {
        let (res,): (i64,) = sqlx::query_as(
            r#"
SELECT COUNT(1)
    FROM uncommitted_blocks
    WHERE file_id = ? AND block_hash = ?
    LIMIT 1
"#,
        )
        .bind(file_id)
        .bind(block_hash.to_string())
        .fetch_one(self.db.as_ref())
        .await?;

        Ok(res > 0)
    }

    pub async fn get_uncommitted_blocks(&self, limit: i64) -> Result<Vec<PublishedUncommittedBlock>> {
        let res: Vec<PublishedUncommittedBlockRow> = sqlx::query_as(
            r#"
SELECT file_id, block_hash, rank, `index`
    FROM uncommitted_blocks
    LIMIT ?
"#,
        )
        .bind(limit)
        .fetch_all(self.db.as_ref())
        .await?;

        let res: Vec<PublishedUncommittedBlock> = res.into_iter().filter_map(|r| r.into().ok()).collect();
        Ok(res)
    }

    pub async fn find_uncommitted_blocks_by_file_id(&self, file_id: &str) -> Result<Vec<PublishedUncommittedBlock>> {
        let res: Vec<PublishedUncommittedBlockRow> = sqlx::query_as(
            r#"
SELECT file_id, block_hash, rank, `index`
    FROM uncommitted_blocks
    WHERE file_id = ?
"#,
        )
        .bind(file_id)
        .fetch_all(self.db.as_ref())
        .await?;

        let res: Vec<PublishedUncommittedBlock> = res.into_iter().filter_map(|r| r.into().ok()).collect();
        Ok(res)
    }

    pub async fn insert_or_ignore_uncommitted_block(&self, item: &PublishedUncommittedBlock) -> Result<()> {
        let row = PublishedUncommittedBlockRow::from(item)?;
        sqlx::query(
            r#"
INSERT INTO uncommitted_blocks (file_id, block_hash, rank, `index`)
    VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING
"#,
        )
        .bind(row.file_id.to_string())
        .bind(row.block_hash.to_string())
        .bind(row.rank)
        .bind(row.index)
        .execute(self.db.as_ref())
        .await?;

        Ok(())
    }

    pub async fn delete_uncommitted_blocks(&self, blocks: &[PublishedUncommittedBlock]) -> Result<()> {
        let mut tx = self.db.begin().await?;

        let rows: Vec<PublishedUncommittedBlockRow> = blocks.iter().filter_map(|b| PublishedUncommittedBlockRow::from(b).ok()).collect();

        for r in rows {
            sqlx::query(
                r#"
DELETE FROM uncommitted_blocks
    WHERE file_id = ? AND block_hash = ? AND rank = ? AND `index` = ?
"#,
            )
            .bind(r.file_id)
            .bind(r.block_hash)
            .bind(r.rank)
            .bind(r.index)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;

        Ok(())
    }
}

#[derive(Clone)]
pub struct PublicationRecord {
    pub publication_id: String,
    pub root_hash: OmniHash,
    pub file_name: String,
    pub size: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(sqlx::FromRow)]
struct PublicationRecordRow {
    publication_id: String,
    root_hash: String,
    file_name: String,
    size: i64,
    created_at: StoredTimestamp,
    updated_at: StoredTimestamp,
}

impl PublicationRecordRow {
    fn into(self) -> Result<PublicationRecord> {
        Ok(PublicationRecord {
            publication_id: self.publication_id,
            root_hash: OmniHash::from_str(self.root_hash.as_str()).unwrap(),
            file_name: self.file_name,
            size: self.size,
            created_at: self.created_at.into(),
            updated_at: self.updated_at.into(),
        })
    }
}

#[derive(sqlx::FromRow)]
struct PublishedCommittedFileRow {
    root_hash: String,
    file_name: String,
    block_size: u32,
    attrs: Option<String>,
    created_at: StoredTimestamp,
    updated_at: StoredTimestamp,
}

impl PublishedCommittedFileRow {
    pub fn into(self) -> Result<PublishedCommittedFile> {
        Ok(PublishedCommittedFile {
            root_hash: OmniHash::from_str(self.root_hash.as_str()).unwrap(),
            file_name: self.file_name,
            block_size: self.block_size,
            attrs: self.attrs,
            created_at: self.created_at.into(),
            updated_at: self.updated_at.into(),
        })
    }

    #[allow(unused)]
    pub fn from(item: &PublishedCommittedFile) -> Result<Self> {
        Ok(Self {
            root_hash: item.root_hash.to_string(),
            file_name: item.file_name.to_string(),
            block_size: item.block_size,
            attrs: item.attrs.as_ref().map(|n| n.to_string()),
            created_at: StoredTimestamp::from(item.created_at),
            updated_at: StoredTimestamp::from(item.updated_at),
        })
    }
}

#[derive(sqlx::FromRow)]
pub struct PublishedCommittedBlockRow {
    pub root_hash: String,
    pub block_hash: String,
    pub rank: u32,
    pub index: u32,
}

impl PublishedCommittedBlockRow {
    #[allow(unused)]
    pub fn into(self) -> Result<PublishedCommittedBlock> {
        Ok(PublishedCommittedBlock {
            root_hash: OmniHash::from_str(self.root_hash.as_str()).unwrap(),
            block_hash: OmniHash::from_str(self.block_hash.as_str()).unwrap(),
            rank: self.rank,
            index: self.index,
        })
    }

    #[allow(unused)]
    pub fn from(item: &PublishedCommittedBlock) -> Result<Self> {
        Ok(Self {
            root_hash: item.root_hash.to_string(),
            block_hash: item.block_hash.to_string(),
            rank: item.rank,
            index: item.index,
        })
    }
}

#[derive(sqlx::FromRow)]
struct PublishedUncommittedFileRow {
    pub id: String,
    pub file_path: String,
    pub file_name: String,
    pub size: Option<i64>,
    pub received_bytes: i64,
    pub block_size: u32,
    pub attrs: Option<String>,
    pub source_owned: bool,
    pub source_modified_at: Option<i64>,
    pub priority: i64,
    pub status: PublishedUncommittedFileStatus,
    pub failed_reason: Option<String>,
    pub created_at: StoredTimestamp,
    pub updated_at: StoredTimestamp,
}

impl PublishedUncommittedFileRow {
    pub fn into(self) -> Result<PublishedUncommittedFile> {
        Ok(PublishedUncommittedFile {
            id: self.id,
            file_path: self.file_path,
            file_name: self.file_name,
            size: self.size,
            received_bytes: self.received_bytes,
            block_size: self.block_size,
            attrs: self.attrs,
            source_owned: self.source_owned,
            source_modified_at: self.source_modified_at,
            priority: self.priority,
            status: self.status,
            failed_reason: self.failed_reason,
            created_at: self.created_at.into(),
            updated_at: self.updated_at.into(),
        })
    }

    #[allow(unused)]
    pub fn from(item: &PublishedUncommittedFile) -> Result<Self> {
        Ok(Self {
            id: item.id.to_string(),
            file_path: item.file_path.to_string(),
            file_name: item.file_name.to_string(),
            size: item.size,
            received_bytes: item.received_bytes,
            block_size: item.block_size,
            attrs: item.attrs.as_ref().map(|n| n.to_string()),
            source_owned: item.source_owned,
            source_modified_at: item.source_modified_at,
            priority: item.priority,
            status: item.status.clone(),
            failed_reason: item.failed_reason.as_ref().map(|n| n.to_string()),
            created_at: StoredTimestamp::from(item.created_at),
            updated_at: StoredTimestamp::from(item.updated_at),
        })
    }
}

#[derive(sqlx::FromRow)]
pub struct PublishedUncommittedBlockRow {
    pub file_id: String,
    pub block_hash: String,
    pub rank: u32,
    pub index: u32,
}

impl PublishedUncommittedBlockRow {
    pub fn into(self) -> Result<PublishedUncommittedBlock> {
        Ok(PublishedUncommittedBlock {
            file_id: self.file_id,
            block_hash: OmniHash::from_str(self.block_hash.as_str()).unwrap(),
            rank: self.rank,
            index: self.index,
        })
    }

    #[allow(unused)]
    pub fn from(item: &PublishedUncommittedBlock) -> Result<Self> {
        Ok(Self {
            file_id: item.file_id.to_string(),
            block_hash: item.block_hash.to_string(),
            rank: item.rank,
            index: item.index,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use jiff::Timestamp;
    use testresult::TestResult;

    use omnius_core_base::clock::{Clock, FakeClockUtc};
    use omnius_core_omnikit::generated::omni_hash::{OmniHash, OmniHashAlgorithmType};

    use crate::core::negotiator::file::model::{
        PublishedCommittedBlock, PublishedCommittedFile, PublishedUncommittedBlock, PublishedUncommittedFile, PublishedUncommittedFileStatus,
    };

    use super::FilePublisherRepo;

    #[tokio::test]
    async fn failed_replacement_is_atomic_and_requires_failed_status() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (repo, now) = create_repo(dir.path()).await?;
        repo.insert_uncommitted_file(&uncommitted_file("old", "a", now)).await?;
        let replacement = uncommitted_file("new", "a", now);
        assert!(!repo.replace_failed_file("old", &replacement).await?);
        assert!(repo.contains_uncommitted_file("old").await?);
        assert!(!repo.contains_uncommitted_file("new").await?);
        repo.update_uncommitted_file_status("old", &PublishedUncommittedFileStatus::Pending, &PublishedUncommittedFileStatus::Processing)
            .await?;
        repo.update_uncommitted_file_as_failed("old", "failure").await?;
        let block = PublishedUncommittedBlock {
            file_id: "old".to_string(),
            block_hash: hash(b"block"),
            rank: 0,
            index: 0,
        };
        repo.insert_or_ignore_uncommitted_block(&block).await?;
        repo.insert_uncommitted_file(&uncommitted_file("new", "b", now)).await?;
        assert!(repo.replace_failed_file("old", &replacement).await.is_err());
        assert!(repo.contains_uncommitted_file("old").await?);
        assert!(repo.contains_uncommitted_block("old", &block.block_hash).await?);
        repo.delete_uncommitted_file("new").await?;
        assert!(repo.replace_failed_file("old", &replacement).await?);
        assert!(!repo.contains_uncommitted_file("old").await?);
        assert!(!repo.contains_uncommitted_block("old", &block.block_hash).await?);
        assert!(repo.find_uncommitted_file_by_id("new").await?.unwrap().status == PublishedUncommittedFileStatus::Pending);
        Ok(())
    }

    #[tokio::test]
    async fn connections_use_durable_pragmas() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (repo, _) = create_repo(dir.path()).await?;
        // 同時に確保して、pool が新しく開く connection も確認する。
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

    #[tokio::test]
    async fn uncommitted_queries_round_trip() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (repo, now) = create_repo(dir.path()).await?;

        let file = uncommitted_file("1", "a.txt", now);
        repo.insert_uncommitted_file(&file).await?;
        assert!(repo.contains_uncommitted_file("1").await?);
        assert_eq!(repo.get_uncommitted_files().await?.len(), 1);
        let found = repo.find_uncommitted_file_by_id("1").await?.unwrap();
        assert_eq!(found.file_path, "/tmp/a.txt");
        assert_eq!(found.attrs.as_deref(), Some("attrs"));
        assert!(found.status == PublishedUncommittedFileStatus::Pending);
        assert_eq!(repo.find_uncommitted_file_by_encoding_next().await?.unwrap().id, "1");

        let block = PublishedUncommittedBlock {
            file_id: "1".to_string(),
            block_hash: hash(b"block"),
            rank: 0,
            index: 0,
        };
        repo.insert_or_ignore_uncommitted_block(&block).await?;
        repo.insert_or_ignore_uncommitted_block(&block).await?;
        assert!(repo.contains_uncommitted_block("1", &block.block_hash).await?);
        assert_eq!(repo.get_uncommitted_blocks(10).await?.len(), 1);
        assert_eq!(repo.find_uncommitted_blocks_by_file_id("1").await?.len(), 1);
        repo.delete_uncommitted_blocks(std::slice::from_ref(&block)).await?;
        assert!(!repo.contains_uncommitted_block("1", &block.block_hash).await?);

        repo.update_uncommitted_file_status("1", &PublishedUncommittedFileStatus::Pending, &PublishedUncommittedFileStatus::Processing)
            .await?;
        assert!(repo.find_uncommitted_file_by_id("1").await?.unwrap().status == PublishedUncommittedFileStatus::Processing);
        assert!(repo.find_uncommitted_file_by_encoding_next().await?.is_none());

        repo.update_uncommitted_file_as_failed("1", "reason").await?;
        let failed = repo.find_uncommitted_file_by_id("1").await?.unwrap();
        assert!(failed.status == PublishedUncommittedFileStatus::Failed);
        assert_eq!(failed.failed_reason.as_deref(), Some("reason"));

        repo.delete_uncommitted_file("1").await?;
        assert!(!repo.contains_uncommitted_file("1").await?);

        Ok(())
    }

    #[tokio::test]
    async fn commit_moves_uncommitted_file_to_committed() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (repo, now) = create_repo(dir.path()).await?;
        let root_hash = hash(b"root");

        repo.insert_uncommitted_file(&uncommitted_file("1", "a.txt", now)).await?;
        repo.insert_or_ignore_uncommitted_block(&PublishedUncommittedBlock {
            file_id: "1".to_string(),
            block_hash: root_hash.clone(),
            rank: 1,
            index: 0,
        })
        .await?;
        let committed_block = PublishedCommittedBlock {
            root_hash: root_hash.clone(),
            block_hash: root_hash.clone(),
            rank: 1,
            index: 0,
        };
        repo.commit_file_with_blocks(&committed_file(&root_hash, "a.txt", now), &[committed_block], "1", 7).await?;

        assert!(!repo.contains_uncommitted_file("1").await?);
        assert!(repo.find_uncommitted_blocks_by_file_id("1").await?.is_empty());
        assert!(repo.contains_committed_file(&root_hash).await?);
        assert!(repo.contains_committed_block(&root_hash, &root_hash).await?);
        let found = repo.find_committed_file_by_root_hash(&root_hash).await?.unwrap();
        assert_eq!(found.file_name, "a.txt");
        assert_eq!(found.attrs.as_deref(), Some("attrs"));

        repo.insert_uncommitted_file(&uncommitted_file("2", "b.txt", now)).await?;
        repo.commit_file_without_blocks(&committed_file(&root_hash, "b.txt", now), "2", 0).await?;
        assert!(!repo.contains_uncommitted_file("2").await?);

        repo.insert_committed_file(&committed_file(&hash(b"other"), "c.txt", now)).await?;
        assert_eq!(repo.get_committed_files().await?.len(), 3);

        Ok(())
    }

    async fn create_repo(dir: &std::path::Path) -> TestResult<(FilePublisherRepo, Timestamp)> {
        let clock = Arc::new(FakeClockUtc::new("2000-01-01T00:00:00Z".parse::<Timestamp>()?));
        let now = clock.now();
        Ok((FilePublisherRepo::new(dir, clock).await?, now))
    }

    fn uncommitted_file(id: &str, file_name: &str, now: Timestamp) -> PublishedUncommittedFile {
        PublishedUncommittedFile {
            id: id.to_string(),
            file_path: format!("/tmp/{file_name}"),
            file_name: file_name.to_string(),
            size: None,
            received_bytes: 0,
            block_size: 1024,
            attrs: Some("attrs".to_string()),
            source_owned: false,
            source_modified_at: None,
            priority: 0,
            status: PublishedUncommittedFileStatus::Pending,
            failed_reason: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn committed_file(root_hash: &OmniHash, file_name: &str, now: Timestamp) -> PublishedCommittedFile {
        PublishedCommittedFile {
            root_hash: root_hash.clone(),
            file_name: file_name.to_string(),
            block_size: 1024,
            attrs: Some("attrs".to_string()),
            created_at: now,
            updated_at: now,
        }
    }

    fn hash(value: &[u8]) -> OmniHash {
        OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, value)
    }
}
