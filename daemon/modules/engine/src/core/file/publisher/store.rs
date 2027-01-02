use std::{
    collections::HashSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use parking_lot::Mutex;
use tokio::{
    io::{AsyncSeekExt, AsyncWriteExt},
    sync::{Mutex as TokioMutex, Notify},
};
use tokio_util::bytes::Bytes;

use omnius_core_base::{clock::Clock, tsid::TsidProvider};
use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::{
    base::storage::key_value_rocksdb_storage::KeyValueRocksdbStorage,
    core::file::publisher::{
        published_committed_file_record::{PublishedCommittedBlockRecord, PublishedCommittedFileRecord},
        published_file_record::PublishedFileRecord,
        published_uncommitted_file_record::{PublishedUncommittedBlockRecord, PublishedUncommittedFileRecord, PublishedUncommittedFileRecordStatus},
    },
    generated::axus::file::MAX_BLOCK_LENGTH,
    model::{AppendContentResult, PublishedFileRemoveResult},
    prelude::*,
};

use super::{
    repo::{DUPLICATE_COMMITTED_FILE_MESSAGE, FilePublisherRepo},
    util,
};

pub struct FilePublisherStore {
    repo: FilePublisherRepo,
    blocks_storage: KeyValueRocksdbStorage,
    lock: TokioMutex<()>,
    tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>,
    clock: Arc<dyn Clock + Send + Sync>,
    sweep_needed: AtomicBool,
    sweep_notify: Notify,
}

impl FilePublisherStore {
    pub async fn open(state_dir: &Path, tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>, clock: Arc<dyn Clock + Send + Sync>) -> Result<Arc<Self>> {
        let repo_dir = state_dir.join("repo");
        tokio::fs::create_dir_all(&repo_dir).await?;
        let store = Arc::new(Self {
            repo: FilePublisherRepo::new(&repo_dir, clock.clone()).await?,
            blocks_storage: KeyValueRocksdbStorage::new(state_dir.join("blocks"), tsid_provider.clone()).await?,
            lock: TokioMutex::new(()),
            tsid_provider,
            clock,
            sweep_needed: AtomicBool::new(false),
            sweep_notify: Notify::new(),
        });
        {
            let _guard = store.lock.lock().await;
            store.blocks_storage.shrink(|key| !key.starts_with(b"U/")).await?;
            store.repo.recover().await?;
            store.repo.reconcile_receiving().await?;
            store.sweep_locked().await?;
        }
        Ok(store)
    }

    pub async fn import(&self, file_path: &str, file_name: &str, block_size: u32, attrs: Option<&str>, priority: i64) -> Result<String> {
        if block_size == 0 {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("block size must be nonzero"));
        }
        if block_size > MAX_BLOCK_LENGTH {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message(format!("block size must be at most {MAX_BLOCK_LENGTH} bytes")));
        }
        let _guard = self.lock.lock().await;
        let existing = self
            .repo
            .get_uncommitted_files()
            .await?
            .into_iter()
            .find(|file| file.file_path == file_path && file.file_name == file_name);
        if existing.as_ref().is_some_and(|file| file.status != PublishedUncommittedFileRecordStatus::Failed) {
            return Err(Error::new(ErrorKind::AlreadyExists));
        }
        let id = self.tsid_provider.lock().create().to_string();
        let now = self.clock.now();
        let file = PublishedUncommittedFileRecord {
            id: id.clone(),
            file_path: file_path.to_string(),
            file_name: file_name.to_string(),
            size: None,
            received_bytes: 0,
            block_size,
            attrs: attrs.map(str::to_string),
            source_owned: false,
            source_modified_at: None,
            priority,
            status: PublishedUncommittedFileRecordStatus::Pending,
            failed_reason: None,
            created_at: now,
            updated_at: now,
        };
        if let Some(previous) = existing {
            if !self.repo.replace_failed_file(&previous.id, &file).await? {
                return Err(Error::new(ErrorKind::AlreadyExists));
            }
            if let Err(error) = self.cleanup_blocks_locked(&previous.id).await {
                warn!(?error, "failed import block cleanup failed");
                self.sweep_after_failure_locked().await;
            }
        } else {
            self.repo.insert_uncommitted_file(&file).await?;
        }
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_published_file(
        &self,
        staging_dir: &Path,
        file_name: &str,
        size: i64,
        block_size: u32,
        attrs: Option<&str>,
        priority: i64,
    ) -> Result<PublishedUncommittedFileRecord> {
        if size < 0 {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("file size must not be negative"));
        }
        if block_size == 0 {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("block size must be nonzero"));
        }
        if block_size > MAX_BLOCK_LENGTH {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message(format!("block size must be at most {MAX_BLOCK_LENGTH} bytes")));
        }

        let _guard = self.lock.lock().await;
        let id = self.tsid_provider.lock().create().to_string();
        if self.repo.contains_uncommitted_file(&id).await? || self.repo.find_committed_file_by_id(&id).await?.is_some() {
            return Err(Error::new(ErrorKind::AlreadyExists).with_message("published file id already exists"));
        }
        tokio::fs::create_dir_all(staging_dir).await?;
        let file_path = staging_dir.join(&id);
        tokio::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&file_path).await?;
        let now = self.clock.now();
        let file = PublishedUncommittedFileRecord {
            id,
            file_path: file_path.to_string_lossy().to_string(),
            file_name: file_name.to_string(),
            size: Some(size),
            received_bytes: 0,
            block_size,
            attrs: attrs.map(str::to_string),
            source_owned: true,
            source_modified_at: None,
            priority,
            status: if size == 0 {
                PublishedUncommittedFileRecordStatus::Pending
            } else {
                PublishedUncommittedFileRecordStatus::Receiving
            },
            failed_reason: None,
            created_at: now,
            updated_at: now,
        };
        self.repo.insert_uncommitted_file(&file).await?;
        Ok(file)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn import_library(&self, file_path: &str, file_name: &str, size: i64, modified_at: i64, block_size: u32) -> Result<PublishedUncommittedFileRecord> {
        if size < 0 {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("file size must not be negative"));
        }
        if block_size == 0 || block_size > MAX_BLOCK_LENGTH {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message(format!("block size must be between 1 and {MAX_BLOCK_LENGTH} bytes")));
        }
        let _guard = self.lock.lock().await;
        let active = self.repo.get_uncommitted_files().await?.into_iter().any(|file| {
            file.file_path == file_path
                && file.file_name == file_name
                && matches!(
                    file.status,
                    PublishedUncommittedFileRecordStatus::Receiving | PublishedUncommittedFileRecordStatus::Pending | PublishedUncommittedFileRecordStatus::Processing
                )
        });
        if active {
            return Err(Error::new(ErrorKind::AlreadyExists).with_message("the library file is already being published"));
        }
        let id = self.tsid_provider.lock().create().to_string();
        let now = self.clock.now();
        let file = PublishedUncommittedFileRecord {
            id,
            file_path: file_path.to_string(),
            file_name: file_name.to_string(),
            size: Some(size),
            received_bytes: size,
            block_size,
            attrs: None,
            source_owned: false,
            source_modified_at: Some(modified_at),
            priority: 0,
            status: PublishedUncommittedFileRecordStatus::Pending,
            failed_reason: None,
            created_at: now,
            updated_at: now,
        };
        self.repo.insert_uncommitted_file(&file).await?;
        Ok(file)
    }

    pub async fn append_content(&self, id: &str, offset: i64, bytes: Bytes) -> Result<AppendContentResult> {
        let _guard = self.lock.lock().await;
        let Some(file) = self.repo.find_uncommitted_file_by_id(id).await? else {
            return Ok(AppendContentResult::NotReceiving);
        };
        if file.status != PublishedUncommittedFileRecordStatus::Receiving {
            return Ok(AppendContentResult::NotReceiving);
        }
        if offset != file.received_bytes {
            return Ok(AppendContentResult::OffsetMismatch {
                received_bytes: file.received_bytes,
            });
        }
        let size = file.size.unwrap_or(0);
        let end = offset.saturating_add(i64::try_from(bytes.len()).unwrap_or(i64::MAX));
        if end > size {
            return Ok(AppendContentResult::TooLarge { size });
        }

        {
            let mut handle = tokio::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&file.file_path).await?;
            handle.seek(std::io::SeekFrom::Start(u64::try_from(offset).unwrap_or(0))).await?;
            handle.write_all(&bytes).await?;
            handle.flush().await?;
            if end == size {
                handle.set_len(u64::try_from(size).unwrap_or(0)).await?;
            }
        }

        if !self.repo.update_received_bytes(id, offset, end).await? {
            let current = self.repo.find_uncommitted_file_by_id(id).await?;
            return Ok(AppendContentResult::OffsetMismatch {
                received_bytes: current.map(|file| file.received_bytes).unwrap_or(0),
            });
        }
        if end == size {
            self.repo.complete_receiving(id).await?;
        }
        Ok(AppendContentResult::Accepted { received_bytes: end })
    }

    /// Cancels the published file unless it has already ended, and returns its state after the call.
    pub async fn cancel_published_file(&self, id: &str) -> Result<Option<PublishedFileRecord>> {
        let _guard = self.lock.lock().await;
        let Some(file) = self.repo.find_uncommitted_file_by_id(id).await? else {
            return self.get_published_file(id).await;
        };
        if !self.repo.mark_canceled(id).await? {
            return Ok(Some(PublishedFileRecord::Uncommitted(file)));
        }
        self.delete_source(&file).await;
        if let Err(error) = self.cleanup_blocks_locked(id).await {
            warn!(?error, "canceled published file block cleanup failed");
            self.sweep_after_failure_locked().await;
        }
        self.get_published_file(id).await
    }

    pub async fn get_published_file(&self, id: &str) -> Result<Option<PublishedFileRecord>> {
        if let Some(file) = self.repo.find_uncommitted_file_by_id(id).await? {
            return Ok(Some(PublishedFileRecord::Uncommitted(file)));
        }
        let Some(file) = self.repo.find_committed_file_by_id(id).await? else {
            return Ok(None);
        };
        Ok(Some(PublishedFileRecord::Committed(file)))
    }

    pub async fn list_published_files(&self) -> Result<Vec<PublishedFileRecord>> {
        let mut views: Vec<PublishedFileRecord> = self.repo.get_uncommitted_files().await?.into_iter().map(PublishedFileRecord::Uncommitted).collect();
        for file in self.repo.get_committed_files().await? {
            views.push(PublishedFileRecord::Committed(file));
        }
        Ok(views)
    }

    pub async fn remove_published_file(&self, id: &str) -> Result<PublishedFileRemoveResult> {
        let _guard = self.lock.lock().await;
        if let Some(file) = self.repo.find_uncommitted_file_by_id(id).await? {
            if matches!(
                file.status,
                PublishedUncommittedFileRecordStatus::Receiving | PublishedUncommittedFileRecordStatus::Pending | PublishedUncommittedFileRecordStatus::Processing
            ) {
                return Ok(PublishedFileRemoveResult::Active);
            }
            self.repo.delete_uncommitted_file(id).await?;
            self.delete_source(&file).await;
            if let Err(error) = self.cleanup_blocks_locked(id).await {
                warn!(?error, "removed published file block cleanup failed");
                self.sweep_after_failure_locked().await;
            }
            return Ok(PublishedFileRemoveResult::Removed);
        }

        let Some(file) = self.repo.find_committed_file_by_id(id).await? else {
            return Ok(PublishedFileRemoveResult::NotFound);
        };
        self.repo.remove_committed_file(&file.root_hash, &file.file_name).await?;
        if !self.repo.contains_committed_file(&file.root_hash).await? {
            let result = self.delete_prefix(&format!("C/{}/", file.root_hash)).await;
            if result.is_err() {
                self.sweep_after_failure_locked().await;
            }
            result?;
        }
        Ok(PublishedFileRemoveResult::Removed)
    }

    async fn delete_source(&self, file: &PublishedUncommittedFileRecord) {
        if !file.source_owned {
            return;
        }
        match tokio::fs::remove_file(&file.file_path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => warn!(?error, path = file.file_path, "staged file deletion failed"),
        }
    }

    pub async fn next_file(&self) -> Result<Option<PublishedUncommittedFileRecord>> {
        self.repo.find_uncommitted_file_by_encoding_next().await
    }

    pub async fn claim(&self, id: &str) -> Result<Option<PublishedUncommittedFileRecord>> {
        let _guard = self.lock.lock().await;
        let Some(mut file) = self.repo.find_uncommitted_file_by_id(id).await? else {
            return Ok(None);
        };
        if file.status != PublishedUncommittedFileRecordStatus::Pending {
            return Ok(None);
        }
        if !self
            .repo
            .update_uncommitted_file_status(id, &PublishedUncommittedFileRecordStatus::Pending, &PublishedUncommittedFileRecordStatus::Processing)
            .await?
        {
            return Ok(None);
        }
        file.status = PublishedUncommittedFileRecordStatus::Processing;
        Ok(Some(file))
    }

    pub async fn write_block(&self, block: &PublishedUncommittedBlockRecord, bytes: Bytes) -> Result<bool> {
        let _guard = self.lock.lock().await;
        if !self
            .repo
            .find_uncommitted_file_by_id(&block.file_id)
            .await?
            .is_some_and(|file| file.status == PublishedUncommittedFileRecordStatus::Processing)
        {
            return Ok(false);
        }
        self.blocks_storage
            .put_value(util::gen_uncommitted_block_path(&block.file_id, &block.block_hash), bytes, true)
            .await?;
        self.repo.insert_or_ignore_uncommitted_block(block).await?;
        Ok(true)
    }

    pub async fn fail(&self, id: &str, reason: &str) -> Result<()> {
        let _guard = self.lock.lock().await;
        let file = self.repo.find_uncommitted_file_by_id(id).await?;
        self.repo.update_uncommitted_file_as_failed(id, reason).await?;
        if let Some(file) = file {
            self.delete_source(&file).await;
        }
        Ok(())
    }

    pub async fn cancel(&self, id: &str) -> Result<()> {
        let _guard = self.lock.lock().await;
        self.repo.delete_uncommitted_file(id).await
    }

    pub async fn cleanup_blocks(&self, id: &str) -> Result<()> {
        let _guard = self.lock.lock().await;
        let result = self.cleanup_blocks_locked(id).await;
        if result.is_err() {
            self.sweep_after_failure_locked().await;
        }
        result
    }

    async fn cleanup_blocks_locked(&self, id: &str) -> Result<()> {
        self.delete_prefix(&format!("U/{id}/")).await?;
        let blocks = self.repo.find_uncommitted_blocks_by_file_id(id).await?;
        self.repo.delete_uncommitted_blocks(&blocks).await
    }

    fn keys_with_prefix(&self, prefix: &str) -> Result<Vec<Vec<u8>>> {
        let mut iter = self.blocks_storage.get_keys()?;
        let keys = iter.by_ref().filter(|key| key.starts_with(prefix.as_bytes())).map(|key| key.into_vec()).collect();
        iter.status()?;
        Ok(keys)
    }

    async fn delete_prefix(&self, prefix: &str) -> Result<()> {
        self.blocks_storage.delete_bulk(&self.keys_with_prefix(prefix)?).await
    }

    pub fn needs_sweep(&self) -> bool {
        self.sweep_needed.load(Ordering::Relaxed)
    }

    pub async fn sweep_requested(&self) {
        self.sweep_notify.notified().await;
    }

    pub async fn sweep(&self) -> Result<()> {
        let _guard = self.lock.lock().await;
        self.sweep_needed.store(true, Ordering::Relaxed);
        self.sweep_locked().await
    }

    async fn sweep_locked(&self) -> Result<()> {
        // 参照をすべて読めた後にだけ、同じ mutex 内で key を削除する。
        let (roots, ids) = self.repo.get_block_references().await?;
        self.blocks_storage
            .shrink(move |key| {
                let Ok(key) = std::str::from_utf8(key) else {
                    return false;
                };
                let Some((kind, key)) = key.split_once('/') else {
                    return false;
                };
                let Some((reference, _)) = key.split_once('/') else {
                    return false;
                };
                match kind {
                    "U" => ids.contains(reference),
                    "C" => roots.contains(reference),
                    _ => false,
                }
            })
            .await?;
        self.sweep_needed.store(false, Ordering::Relaxed);
        Ok(())
    }

    async fn sweep_after_failure_locked(&self) {
        self.sweep_needed.store(true, Ordering::Relaxed);
        self.sweep_notify.notify_one();
        if let Err(error) = self.sweep_locked().await {
            warn!(?error, "publisher block sweep failed");
        }
    }

    pub async fn commit(&self, file: &PublishedUncommittedFileRecord, root_hash: &OmniHash, blocks: &[PublishedUncommittedBlockRecord]) -> Result<bool> {
        let _guard = self.lock.lock().await;
        let result = self.commit_locked(file, root_hash, blocks).await;
        if result.is_err() {
            self.sweep_after_failure_locked().await;
        }
        if matches!(result, Ok(true)) {
            self.delete_source(file).await;
        }
        result
    }

    async fn commit_locked(&self, file: &PublishedUncommittedFileRecord, root_hash: &OmniHash, blocks: &[PublishedUncommittedBlockRecord]) -> Result<bool> {
        // Only a library file records the size and the modification time it was read at; a plain import has neither.
        if let Some(expected_modified_at) = file.source_modified_at.filter(|_| !file.source_owned) {
            let metadata = tokio::fs::metadata(&file.file_path).await?;
            let modified_at = Self::modified_at(&metadata);
            if metadata.len() != u64::try_from(file.size.unwrap_or(-1)).unwrap_or(u64::MAX) || modified_at != expected_modified_at {
                return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library file changed during the import"));
            }
        }
        if !self
            .repo
            .find_uncommitted_file_by_id(&file.id)
            .await?
            .is_some_and(|file| file.status == PublishedUncommittedFileRecordStatus::Processing)
        {
            return Ok(false);
        }
        if self.repo.find_committed_file(root_hash, &file.file_name).await?.is_some() {
            return Err(Error::new(ErrorKind::AlreadyExists).with_message(DUPLICATE_COMMITTED_FILE_MESSAGE));
        }
        let now = self.clock.now();
        let committed = PublishedCommittedFileRecord {
            id: file.id.clone(),
            root_hash: root_hash.clone(),
            file_name: file.file_name.clone(),
            size: file.size.unwrap_or(0),
            block_size: file.block_size,
            attrs: file.attrs.clone(),
            created_at: now,
            updated_at: now,
        };
        if self.repo.contains_committed_file(root_hash).await? {
            self.cleanup_blocks_locked(&file.id).await?;
            self.repo.commit_file_without_blocks(&committed).await?;
        } else {
            let deletions = self.keys_with_prefix(&format!("C/{root_hash}/"))?;
            let mut hashes = HashSet::new();
            let renames: Vec<_> = blocks
                .iter()
                .filter(|block| hashes.insert(&block.block_hash))
                .map(|block| {
                    (
                        util::gen_uncommitted_block_path(&file.id, &block.block_hash).into_bytes(),
                        util::gen_committed_block_path(root_hash, &block.block_hash).into_bytes(),
                    )
                })
                .collect();
            self.blocks_storage.rename_keys(&renames, &deletions).await?;
            let committed_blocks: Vec<_> = blocks
                .iter()
                .map(|block| PublishedCommittedBlockRecord {
                    root_hash: root_hash.clone(),
                    block_hash: block.block_hash.clone(),
                    rank: block.rank,
                    index: block.index,
                })
                .collect();
            self.repo.commit_file_with_blocks(&committed, &committed_blocks).await?;
        }
        Ok(true)
    }

    fn modified_at(metadata: &std::fs::Metadata) -> i64 {
        metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs() as i64 * 1_000_000_000 + i64::from(duration.subsec_nanos()))
            .unwrap_or(0)
    }

    pub async fn remove(&self, root_hash: &OmniHash, file_name: &str) -> Result<()> {
        let _guard = self.lock.lock().await;
        self.repo.remove_committed_file(root_hash, file_name).await?;
        if !self.repo.contains_committed_file(root_hash).await? {
            let result = self.delete_prefix(&format!("C/{root_hash}/")).await;
            if result.is_err() {
                self.sweep_after_failure_locked().await;
            }
            result?;
        }
        Ok(())
    }

    pub async fn read_block(&self, root_hash: &OmniHash, block_hash: &OmniHash) -> Result<Option<Bytes>> {
        Ok(self.blocks_storage.get_value(util::gen_committed_block_path(root_hash, block_hash)).await?.map(Bytes::from))
    }

    /// Which of the blocks are part of a committed file, in one query.
    pub async fn contains_blocks(&self, root_hash: &OmniHash, block_hashes: &[OmniHash]) -> Result<Vec<bool>> {
        self.repo.contains_committed_blocks(root_hash, block_hashes).await
    }

    pub async fn get_published_root_hashes(&self) -> Result<Vec<OmniHash>> {
        Ok(self
            .repo
            .get_committed_files()
            .await?
            .into_iter()
            .map(|file| file.root_hash)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use parking_lot::Mutex;
    use rand::{
        SeedableRng as _,
        rngs::{ChaCha20Rng, SysRng},
    };
    use rand_core::UnwrapErr;
    use testresult::TestResult;

    use omnius_core_base::{
        clock::{Clock, ClockUtc},
        sleeper::SleeperImpl,
        tsid::{TsidProvider, TsidProviderImpl},
    };
    use omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType;

    use crate::{
        base::lifecycle::Shutdown as _,
        core::file::publisher::{FilePublisher, task_encoder::TaskEncoder},
        test_support::{RecordingSleeper, TEST_WATCHDOG},
    };

    use super::*;

    /// A state directory that a test can open more than once.
    struct Fixture {
        dir: tempfile::TempDir,
        ids: Arc<Mutex<dyn TsidProvider + Send + Sync>>,
        clock: Arc<dyn Clock + Send + Sync>,
    }

    impl Fixture {
        fn new() -> TestResult<Self> {
            Ok(Self {
                dir: tempfile::tempdir()?,
                ids: Arc::new(Mutex::new(TsidProviderImpl::new(ClockUtc, ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng)), 8))),
                clock: Arc::new(ClockUtc),
            })
        }

        fn path(&self) -> &Path {
            self.dir.path()
        }

        async fn open(&self) -> Result<Arc<FilePublisherStore>> {
            FilePublisherStore::open(self.path(), self.ids.clone(), self.clock.clone()).await
        }

        async fn publisher(&self) -> Result<Arc<FilePublisher>> {
            FilePublisher::new(self.path(), self.ids.clone(), self.clock.clone(), Arc::new(SleeperImpl)).await
        }

        /// Connects to the database of the store from outside, to put it in a state that the store does not produce itself.
        async fn database(&self) -> TestResult<sqlx::SqliteConnection> {
            use sqlx::Connection as _;
            let options = sqlx::sqlite::SqliteConnectOptions::new().filename(self.path().join("repo").join("sqlite.db"));
            Ok(sqlx::SqliteConnection::connect_with(&options).await?)
        }

        /// Makes every sweep fail before it deletes anything, because it cannot read the references.
        async fn hide_references(&self) -> TestResult {
            sqlx::raw_sql("ALTER TABLE committed_files RENAME TO hidden_files")
                .execute(&mut self.database().await?)
                .await?;
            Ok(())
        }

        /// Makes the next COMMIT that records a committed file fail. A deferred foreign key lets every INSERT before it pass.
        async fn reject_commits(&self) -> TestResult {
            sqlx::raw_sql("CREATE TABLE commit_parent (id INTEGER PRIMARY KEY); CREATE TABLE commit_failure (id INTEGER REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED); CREATE TRIGGER reject_commit AFTER INSERT ON committed_files BEGIN INSERT INTO commit_failure VALUES (1); END;")
                .execute(&mut self.database().await?)
                .await?;
            Ok(())
        }

        async fn accept_commits(&self) -> TestResult {
            sqlx::raw_sql("DROP TRIGGER reject_commit").execute(&mut self.database().await?).await?;
            Ok(())
        }

        async fn restore_references(&self) -> TestResult {
            sqlx::raw_sql("ALTER TABLE hidden_files RENAME TO committed_files")
                .execute(&mut self.database().await?)
                .await?;
            Ok(())
        }
    }

    async fn commit_dummy(store: &FilePublisherStore, id: &str) -> TestResult<OmniHash> {
        let file = store.claim(id).await?.unwrap();
        commit_claimed(store, &file).await
    }

    async fn commit_claimed(store: &FilePublisherStore, file: &PublishedUncommittedFileRecord) -> TestResult<OmniHash> {
        let id = &file.id;
        let hash = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"block");
        let block = PublishedUncommittedBlockRecord {
            file_id: id.to_string(),
            block_hash: hash.clone(),
            rank: 0,
            index: 0,
        };
        assert!(store.write_block(&block, Bytes::from_static(b"block")).await?);
        assert!(store.commit(file, &hash, &[block]).await?);
        Ok(hash)
    }

    async fn import_library_file(store: &FilePublisherStore, path: &std::path::Path) -> TestResult<PublishedUncommittedFileRecord> {
        let metadata = tokio::fs::metadata(path).await?;
        let imported = store
            .import_library(path.to_str().unwrap(), "a", metadata.len() as i64, FilePublisherStore::modified_at(&metadata), 256)
            .await?;
        Ok(store.claim(&imported.id).await?.unwrap())
    }

    async fn stage_blocks(store: &FilePublisherStore, id: &str) -> TestResult<(PublishedUncommittedFileRecord, OmniHash, Vec<PublishedUncommittedBlockRecord>)> {
        let file = store.claim(id).await?.unwrap();
        let mut blocks = Vec::new();
        let mut root = None;
        for (rank, index, bytes) in [
            (0, 0, b"leaf".as_slice()),
            (0, 1, b"leaf".as_slice()),
            (0, 2, b"other".as_slice()),
            (1, 0, b"root".as_slice()),
        ] {
            let hash = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, bytes);
            let block = PublishedUncommittedBlockRecord {
                file_id: id.to_string(),
                block_hash: hash.clone(),
                rank,
                index,
            };
            assert!(store.write_block(&block, Bytes::copy_from_slice(bytes)).await?);
            blocks.push(block);
            root = Some(hash);
        }
        Ok((file, root.unwrap(), blocks))
    }

    fn stored_keys(store: &FilePublisherStore) -> TestResult<HashSet<String>> {
        let mut iter = store.blocks_storage.get_keys()?;
        let keys = iter.by_ref().map(|key| String::from_utf8(key.into_vec())).collect::<std::result::Result<_, _>>()?;
        iter.status()?;
        Ok(keys)
    }

    // Data corruption: a commit that fails must not leave a half-published file.
    #[tokio::test]
    async fn a_failed_metadata_commit_deletes_the_moved_blocks_and_allows_a_retry() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let id = store.import("source", "a", 256, None, 0).await?;
        let (file, root, blocks) = stage_blocks(&store, &id).await?;
        fixture.reject_commits().await?;

        let error = store.commit(&file, &root, &blocks).await.unwrap_err();

        assert!(std::error::Error::source(&error).unwrap().to_string().contains("FOREIGN KEY constraint failed"));
        assert!(stored_keys(&store)?.is_empty());
        assert!(store.get_published_root_hashes().await?.is_empty());
        assert!(!store.needs_sweep());
        fixture.accept_commits().await?;
        store.fail(&id, "commit failed").await?;
        let retry = store.import("source", "a", 256, None, 0).await?;
        let (file, root, blocks) = stage_blocks(&store, &retry).await?;
        assert!(store.commit(&file, &root, &blocks).await?);
        Ok(())
    }

    // Blocks of a published file that are deleted here are lost for good.
    #[tokio::test]
    async fn a_failure_after_a_commit_keeps_the_committed_blocks() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let first = store.import("source", "a", 256, None, 0).await?;
        let (file, root, blocks) = stage_blocks(&store, &first).await?;
        assert!(store.commit(&file, &root, &blocks).await?);
        let committed = stored_keys(&store)?;
        assert_eq!(committed.len(), 3);

        store.fail(&first, "late failure").await?;
        store.cleanup_blocks(&first).await?;
        assert_eq!(stored_keys(&store)?, committed);

        // The second file has the same content, so its failed commit sweeps while the blocks are in use.
        let second = store.import("source", "b", 256, None, 0).await?;
        let (file, _, blocks) = stage_blocks(&store, &second).await?;
        fixture.reject_commits().await?;
        assert!(store.commit(&file, &root, &blocks).await.is_err());
        assert!(!store.needs_sweep());
        assert_eq!(stored_keys(&store)?, committed);
        assert_eq!(store.get_published_root_hashes().await?, [root]);
        Ok(())
    }

    // Data loss: a sweep that does not know what is referenced would delete published blocks.
    #[tokio::test]
    async fn a_sweep_that_cannot_read_the_references_deletes_nothing_until_it_can() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        store.blocks_storage.put_value("U/missing/block", Bytes::from_static(b"value"), true).await?;
        store.blocks_storage.put_value("C/missing/block", Bytes::from_static(b"value"), true).await?;
        let keys = stored_keys(&store)?;

        fixture.hide_references().await?;
        assert!(store.sweep().await.is_err());
        assert!(store.needs_sweep());
        assert_eq!(stored_keys(&store)?, keys);

        fixture.restore_references().await?;
        store.sweep().await?;
        assert!(!store.needs_sweep());
        assert!(stored_keys(&store)?.is_empty());
        Ok(())
    }

    // Concurrency: the cleanup of a failed import can run after its retry has stored blocks.
    #[tokio::test]
    async fn a_late_cleanup_of_a_failed_import_keeps_the_blocks_of_its_retry() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let id = store.import("source", "a", 256, None, 0).await?;
        stage_blocks(&store, &id).await?;
        store.fail(&id, "failed").await?;
        let retry = store.import("source", "a", 256, None, 0).await?;
        assert_ne!(retry, id);
        let (file, root, blocks) = stage_blocks(&store, &retry).await?;

        store.cleanup_blocks(&id).await?;
        store.sweep().await?;

        assert_eq!(stored_keys(&store)?.len(), 3);
        assert!(store.commit(&file, &root, &blocks).await?);
        assert_eq!(store.read_block(&root, &root).await?, Some(Bytes::from_static(b"root")));
        Ok(())
    }

    // A commit moves the blocks first and records the file second, so a crash leaves one of these states.
    #[tokio::test]
    async fn reopen_after_an_interrupted_commit_starts_over_and_after_a_commit_keeps_it() -> TestResult {
        #[derive(Debug, PartialEq)]
        enum Interrupted {
            BeforeTheMove,
            AfterTheMove,
            AfterTheCommit,
        }
        for interrupted in [Interrupted::BeforeTheMove, Interrupted::AfterTheMove, Interrupted::AfterTheCommit] {
            let fixture = Fixture::new()?;
            let store = fixture.open().await?;
            let id = store.import("source", "a", 256, None, 0).await?;
            let (file, root, blocks) = stage_blocks(&store, &id).await?;
            match interrupted {
                Interrupted::BeforeTheMove => {}
                Interrupted::AfterTheMove => {
                    let hashes: HashSet<_> = blocks.iter().map(|block| &block.block_hash).collect();
                    let renames: Vec<_> = hashes
                        .into_iter()
                        .map(|hash| (util::gen_uncommitted_block_path(&id, hash), util::gen_committed_block_path(&root, hash)))
                        .collect();
                    store.blocks_storage.rename_keys(&renames, &[]).await?;
                }
                Interrupted::AfterTheCommit => assert!(store.commit(&file, &root, &blocks).await?),
            }
            drop(store);

            let store = fixture.open().await?;
            if interrupted == Interrupted::AfterTheCommit {
                assert!(matches!(store.get_published_file(&id).await?, Some(PublishedFileRecord::Committed(file)) if file.id == id && file.root_hash == root));
            } else {
                assert!(stored_keys(&store)?.is_empty(), "{interrupted:?}");
                assert!(store.get_published_root_hashes().await?.is_empty(), "{interrupted:?}");
                let (file, root, blocks) = stage_blocks(&store, &id).await?;
                assert!(store.commit(&file, &root, &blocks).await?, "{interrupted:?}");
            }
            assert_eq!(stored_keys(&store)?.len(), 3, "{interrupted:?}");
            assert_eq!(store.read_block(&root, &root).await?, Some(Bytes::from_static(b"root")), "{interrupted:?}");
        }
        Ok(())
    }

    // Concurrency: the background task has to keep retrying the sweep and still shut down, and only the store shows that the sweep is done.
    #[tokio::test]
    async fn the_encoder_retries_a_sweep_with_backoff() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        fixture.hide_references().await?;
        assert!(store.sweep().await.is_err());

        let sleeper = Arc::new(RecordingSleeper::new());
        let task = TaskEncoder::new(store.clone(), fixture.clock.clone(), sleeper.clone()).await?;
        for count in 1..=3 {
            sleeper.wait_count(count).await?;
            if count == 3 {
                fixture.restore_references().await?;
            }
            sleeper.resume_one();
        }
        tokio::time::timeout(TEST_WATCHDOG, async {
            while store.needs_sweep() {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        task.shutdown().await;
        assert_eq!(sleeper.durations(), [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)]);
        Ok(())
    }

    // Compatibility: a block over the maximum length cannot be sent to a peer.
    #[tokio::test]
    async fn import_rejects_a_block_size_over_the_maximum_block_length() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        assert_eq!(
            store.import("source", "a", MAX_BLOCK_LENGTH + 1, None, 0).await.unwrap_err().kind(),
            &ErrorKind::InvalidFormat
        );
        assert!(store.repo.get_uncommitted_files().await?.is_empty());
        store.import("source", "a", MAX_BLOCK_LENGTH, None, 0).await?;
        Ok(())
    }

    // Data loss: a rename that fails must not delete the blocks that a published file uses.
    #[tokio::test]
    async fn rename_failure_keeps_active_blocks_and_sweeps_orphans() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let shared = store.import("shared", "shared", 256, None, 0).await?;
        let shared_root = commit_dummy(&store, &shared).await?;
        let id = store.import("source", "a", 256, None, 0).await?;
        let (file, root, blocks) = stage_blocks(&store, &id).await?;
        let orphan = format!("C/{root}/orphan");
        store.blocks_storage.put_value(&orphan, Bytes::from_static(b"orphan"), true).await?;
        store.blocks_storage.delete(util::gen_uncommitted_block_path(&id, &blocks[2].block_hash)).await?;
        assert_eq!(store.commit(&file, &root, &blocks).await.unwrap_err().kind(), &ErrorKind::NotFound);
        let keys = stored_keys(&store)?;
        assert!(!keys.contains(&orphan));
        assert!(keys.contains(&util::gen_uncommitted_block_path(&id, &blocks[0].block_hash)));
        assert!(keys.contains(&util::gen_uncommitted_block_path(&id, &root)));
        assert!(!keys.iter().any(|key| key.starts_with(&format!("C/{root}/"))));
        assert_eq!(store.read_block(&shared_root, &shared_root).await?, Some(Bytes::from_static(b"block")));
        store.fail(&id, "rename failed").await?;
        store.sweep().await?;
        assert!(!stored_keys(&store)?.iter().any(|key| key.starts_with(&format!("U/{id}/"))));
        Ok(())
    }

    // Data loss: files share blocks by hash, and only the stored keys and rows show that none is overwritten or lost.
    #[tokio::test]
    async fn duplicate_hashes_share_blocks_and_preserve_each_index() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let first = store.import("source", "a", 256, None, 0).await?;
        let (file, root, blocks) = stage_blocks(&store, &first).await?;
        store.blocks_storage.put_value(format!("C/{root}/stale"), Bytes::from_static(b"stale"), true).await?;
        assert!(store.commit(&file, &root, &blocks).await?);
        assert_eq!(stored_keys(&store)?.len(), 3);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM committed_blocks")
            .fetch_one(&mut fixture.database().await?)
            .await?;
        assert_eq!(count, 4);
        let second = store.import("source", "b", 512, Some("other"), 1).await?;
        let file = store.claim(&second).await?.unwrap();
        // The block of the shared root is not overwritten either.
        let block = PublishedUncommittedBlockRecord {
            file_id: second.clone(),
            block_hash: root.clone(),
            rank: 0,
            index: 0,
        };
        store.write_block(&block, Bytes::from_static(b"unused")).await?;
        assert!(store.commit(&file, &root, &[block]).await?);
        assert_eq!(store.read_block(&root, &root).await?, Some(Bytes::from_static(b"root")));
        let files = store.repo.get_committed_files().await?;
        assert_eq!(files.len(), 2);
        let first_file = files.iter().find(|file| file.id == first).unwrap();
        assert_eq!(first_file.block_size, 256);
        assert_eq!(first_file.attrs, None);
        let second_file = files.iter().find(|file| file.id == second).unwrap();
        assert_eq!(second_file.block_size, 512);
        assert_eq!(second_file.attrs.as_deref(), Some("other"));
        assert_eq!(stored_keys(&store)?.len(), 3);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM committed_blocks")
            .fetch_one(&mut fixture.database().await?)
            .await?;
        assert_eq!(count, 4);
        assert!(store.repo.find_uncommitted_file_by_id(&second).await?.is_none());

        let third = store.import("source", "a", 256, None, 0).await?;
        let file = store.claim(&third).await?.unwrap();
        let block = PublishedUncommittedBlockRecord {
            file_id: third.clone(),
            block_hash: root.clone(),
            rank: 0,
            index: 0,
        };
        store.write_block(&block, Bytes::from_static(b"unused")).await?;
        let error = store.commit(&file, &root, &[block]).await.unwrap_err();
        assert_eq!(error.kind(), &ErrorKind::AlreadyExists);
        store.fail(&third, &error.to_string()).await?;
        store.cleanup_blocks(&third).await?;
        assert_eq!(store.repo.get_committed_files().await?.len(), 2);
        assert_eq!(stored_keys(&store)?.len(), 3);
        Ok(())
    }

    // Data loss: a sweep must not delete a block that a published or pending file uses.
    #[tokio::test]
    async fn sweep_uses_current_references_and_keeps_pending_and_processing() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let shared = store.import("shared", "shared", 256, None, 0).await?;
        let root = commit_dummy(&store, &shared).await?;
        let pending = store.import("pending", "pending", 256, None, 0).await?;
        let processing = store.import("processing", "processing", 256, None, 0).await?;
        store.claim(&processing).await?;
        let failed = store.import("failed", "failed", 256, None, 0).await?;
        store.claim(&failed).await?;
        store.fail(&failed, "failed").await?;
        for id in [&pending, &processing, &failed, "missing"] {
            store.blocks_storage.put_value(format!("U/{id}/{root}"), Bytes::from_static(b"value"), true).await?;
        }
        store.blocks_storage.put_value("C/missing/block", Bytes::from_static(b"value"), true).await?;
        store.sweep().await?;
        let keys = stored_keys(&store)?;
        assert_eq!(keys.len(), 3);
        for id in [&pending, &processing] {
            assert!(keys.contains(&format!("U/{id}/{root}")));
        }
        assert!(keys.contains(&util::gen_committed_block_path(&root, &root)));
        Ok(())
    }

    #[tokio::test]
    async fn commit_rejects_a_library_file_that_changed_during_the_import() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let source = fixture.path().join("library.bin");
        tokio::fs::write(&source, b"before").await?;
        let file = import_library_file(&store, &source).await?;
        tokio::fs::write(&source, b"after the change").await?;
        let hash = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"block");
        let block = PublishedUncommittedBlockRecord {
            file_id: file.id.clone(),
            block_hash: hash.clone(),
            rank: 0,
            index: 0,
        };
        assert!(store.write_block(&block, Bytes::from_static(b"block")).await?);
        assert!(store.commit(&file, &hash, &[block]).await.is_err());
        Ok(())
    }

    // Data loss: a row or key left behind by an earlier attempt would block or corrupt the next one.
    #[tokio::test]
    async fn reimport_after_commit_cancel_and_failure() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let first = store.import("source", "a", 256, None, 0).await?;
        assert_eq!(store.import("source", "a", 256, None, 0).await.unwrap_err().kind(), &ErrorKind::AlreadyExists);
        let root = commit_dummy(&store, &first).await?;
        assert!(store.repo.find_uncommitted_file_by_id(&first).await?.is_none());
        let second = store.import("source", "a", 256, None, 0).await?;
        let file = store.claim(&second).await?.unwrap();
        let block = PublishedUncommittedBlockRecord {
            file_id: second.clone(),
            block_hash: root.clone(),
            rank: 0,
            index: 0,
        };
        store.write_block(&block, Bytes::from_static(b"block")).await?;
        let error = store.commit(&file, &root, &[block]).await.unwrap_err();
        assert_eq!(error.kind(), &ErrorKind::AlreadyExists);
        store.fail(&second, &error.to_string()).await?;
        store.cleanup_blocks(&second).await?;
        let failed = store.repo.find_uncommitted_file_by_id(&second).await?.unwrap();
        assert!(failed.status == PublishedUncommittedFileRecordStatus::Failed);
        assert!(failed.failed_reason.is_some());
        assert!(store.blocks_storage.get_keys()?.all(|key| !key.starts_with(b"U/")));
        let third = store.import("source", "a", 256, None, 0).await?;
        store.cancel(&third).await?;
        let fourth = store.import("source", "a", 256, None, 0).await?;
        store.claim(&fourth).await?;
        assert_eq!(store.import("source", "a", 256, None, 0).await.unwrap_err().kind(), &ErrorKind::AlreadyExists);
        store.fail(&fourth, "failure").await?;
        let retry = store.import("source", "a", 512, Some("retry"), 5).await?;
        assert_ne!(retry, fourth);
        assert!(store.repo.find_uncommitted_file_by_id(&fourth).await?.is_none());
        let file = store.repo.find_uncommitted_file_by_id(&retry).await?.unwrap();
        assert!(file.status == PublishedUncommittedFileRecordStatus::Pending);
        assert!(file.failed_reason.is_none());
        assert_eq!(file.block_size, 512);
        assert_eq!(file.attrs.as_deref(), Some("retry"));
        store.cancel(&retry).await?;
        store.fail(&retry, "late failure").await?;
        assert!(store.repo.find_uncommitted_file_by_id(&retry).await?.is_none());
        Ok(())
    }

    // Data loss: two names share the blocks of one root hash, and removing one must not delete them.
    #[tokio::test]
    async fn remove_published_file_by_id_preserves_shared_root_until_last_name() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let first = store.import("source", "a", 256, None, 0).await?;
        let root = commit_dummy(&store, &first).await?;
        match store.get_published_file(&first).await? {
            Some(PublishedFileRecord::Committed(file)) => {
                assert_eq!(file.id, first);
                assert_eq!(file.root_hash, root);
                assert_eq!(file.file_name, "a");
                assert_eq!(file.size, 0);
            }
            _ => panic!("committed published file is not readable"),
        }
        let second = store.import("source", "b", 512, None, 0).await?;
        assert_eq!(commit_dummy(&store, &second).await?, root);
        let ids: HashSet<String> = store
            .list_published_files()
            .await?
            .into_iter()
            .map(|view| match view {
                PublishedFileRecord::Uncommitted(file) => file.id,
                PublishedFileRecord::Committed(file) => file.id,
            })
            .collect();
        assert_eq!(ids, HashSet::from([first.clone(), second.clone()]));
        assert_eq!(store.remove_published_file(&first).await?, PublishedFileRemoveResult::Removed);
        assert!(store.get_published_file(&first).await?.is_none());
        match store.get_published_file(&second).await? {
            Some(PublishedFileRecord::Committed(file)) => assert_eq!(file.id, second),
            _ => panic!("remaining published file is not readable"),
        }
        assert_eq!(store.read_block(&root, &root).await?, Some(Bytes::from_static(b"block")));
        assert_eq!(store.remove_published_file(&second).await?, PublishedFileRemoveResult::Removed);
        assert!(store.get_published_file(&second).await?.is_none());
        assert!(store.read_block(&root, &root).await?.is_none());
        assert_eq!(store.repo.contains_committed_blocks(&root, std::slice::from_ref(&root)).await?, [false]);
        assert!(store.repo.get_committed_files().await?.is_empty());
        Ok(())
    }

    // Data loss: the same for a removal by root hash and name.
    #[tokio::test]
    async fn remove_preserves_shared_root_until_last_name() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let first = store.import("source", "a", 256, None, 0).await?;
        let root = commit_dummy(&store, &first).await?;
        let second = store.import("source", "b", 256, None, 0).await?;
        assert_eq!(commit_dummy(&store, &second).await?, root);
        store.remove(&root, "a").await?;
        assert_eq!(store.read_block(&root, &root).await?, Some(Bytes::from_static(b"block")));
        assert_eq!(store.repo.get_committed_files().await?.len(), 1);
        store.remove(&root, "b").await?;
        assert!(store.read_block(&root, &root).await?.is_none());
        assert_eq!(store.repo.contains_committed_blocks(&root, std::slice::from_ref(&root)).await?, [false]);
        assert!(store.get_published_root_hashes().await?.is_empty());
        Ok(())
    }

    // Data loss: a file whose encoding was interrupted must not stay unpublished after a restart.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_interrupted_encoding_is_resumed_after_a_restart() -> TestResult {
        let fixture = Fixture::new()?;
        let source = fixture.path().join("source");
        tokio::fs::write(&source, b"content").await?;
        let store = fixture.open().await?;
        let id = store.import(source.to_str().unwrap(), "source", 256, None, 0).await?;
        store.claim(&id).await?;
        drop(store);

        let publisher = fixture.publisher().await?;
        wait_published(&publisher).await?;
        publisher.shutdown().await;
        Ok(())
    }

    // Concurrency: the cancel races the encoder, and only the store shows what is left.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancel_during_encode_cleans_own_blocks() -> TestResult {
        let fixture = Fixture::new()?;
        let source = fixture.path().join("source");
        tokio::fs::write(&source, vec![42; 1024 * 1024]).await?;
        let publisher = fixture.publisher().await?;
        let id = publisher.import(source.to_str().unwrap(), "source", 256, None, 0).await?;
        tokio::time::timeout(TEST_WATCHDOG, async {
            while publisher.store.repo.find_uncommitted_blocks_by_file_id(&id).await?.is_empty() {
                tokio::task::yield_now().await;
            }
            Result::Ok(())
        })
        .await??;
        publisher.cancel(&id).await?;
        assert!(publisher.store.repo.find_uncommitted_file_by_id(&id).await?.is_none());
        assert!(publisher.get_published_root_hashes().await?.is_empty());
        tokio::fs::write(&source, b"retry").await?;
        let retry = publisher.import(source.to_str().unwrap(), "source", 256, None, 0).await?;
        assert_ne!(id, retry);
        wait_published(&publisher).await?;
        publisher.shutdown().await;
        assert!(publisher.store.repo.find_uncommitted_file_by_id(&retry).await?.is_none());
        assert!(publisher.store.blocks_storage.get_keys()?.all(|key| !key.starts_with(b"U/")));
        Ok(())
    }

    // Concurrency: the refused removal races the encoder, which must not stop for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_removal_does_not_stop_the_encoder() -> TestResult {
        let fixture = Fixture::new()?;
        let source = fixture.path().join("source");
        tokio::fs::write(&source, vec![42; 64 * 1024]).await?;
        let publisher = fixture.publisher().await?;
        let id = publisher.import(source.to_str().unwrap(), "source", 256, None, 0).await?;
        tokio::time::timeout(TEST_WATCHDOG, async {
            while publisher.store.repo.find_uncommitted_blocks_by_file_id(&id).await?.is_empty() {
                tokio::task::yield_now().await;
            }
            Result::Ok(())
        })
        .await??;
        assert_eq!(publisher.remove_published_file(&id).await?, PublishedFileRemoveResult::Active);
        wait_published(&publisher).await?;
        publisher.shutdown().await;
        Ok(())
    }

    // Concurrency: the encoder has to wake again after a failure, and only the row shows that it failed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn failed_import_uses_new_id_and_wakes_encoder() -> TestResult {
        let fixture = Fixture::new()?;
        let source = fixture.path().join("source");
        let publisher = fixture.publisher().await?;
        let id = publisher.import(source.to_str().unwrap(), "source", 256, None, 0).await?;
        tokio::time::timeout(TEST_WATCHDOG, async {
            loop {
                if publisher
                    .store
                    .repo
                    .find_uncommitted_file_by_id(&id)
                    .await?
                    .is_some_and(|file| file.status == PublishedUncommittedFileRecordStatus::Failed)
                {
                    return Result::Ok(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await??;
        tokio::fs::write(&source, b"retry").await?;
        let retry = publisher.import(source.to_str().unwrap(), "source", 256, None, 0).await?;
        assert_ne!(retry, id);
        wait_published(&publisher).await?;
        publisher.shutdown().await;
        assert!(publisher.store.repo.find_uncommitted_file_by_id(&id).await?.is_none());
        Ok(())
    }

    // Data corruption: an upload that resumes at a wrong offset would publish damaged content.
    #[tokio::test]
    async fn a_published_file_is_created_before_its_content_and_follows_the_offsets() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let staging = fixture.path().join("uploads");
        let file = store.create_published_file(&staging, "a.bin", 4, 256, None, 0).await?;
        assert_eq!(file.status, PublishedUncommittedFileRecordStatus::Receiving);
        assert_eq!(
            store.append_content(&file.id, 1, Bytes::from_static(b"abcd")).await?,
            AppendContentResult::OffsetMismatch { received_bytes: 0 }
        );
        assert_eq!(
            store.append_content(&file.id, 0, Bytes::from_static(b"ab")).await?,
            AppendContentResult::Accepted { received_bytes: 2 }
        );
        assert_eq!(
            store.repo.find_uncommitted_file_by_id(&file.id).await?.unwrap().status,
            PublishedUncommittedFileRecordStatus::Receiving
        );
        assert_eq!(
            store.append_content(&file.id, 2, Bytes::from_static(b"cd")).await?,
            AppendContentResult::Accepted { received_bytes: 4 }
        );
        assert_eq!(
            store.repo.find_uncommitted_file_by_id(&file.id).await?.unwrap().status,
            PublishedUncommittedFileRecordStatus::Pending
        );
        assert_eq!(tokio::fs::read(staging.join(&file.id)).await?, b"abcd");
        store.cancel_published_file(&file.id).await?;
        assert_eq!(
            store.repo.find_uncommitted_file_by_id(&file.id).await?.unwrap().status,
            PublishedUncommittedFileRecordStatus::Canceled
        );
        assert_eq!(store.remove_published_file(&file.id).await?, PublishedFileRemoveResult::Removed);
        assert!(store.repo.find_uncommitted_file_by_id(&file.id).await?.is_none());
        assert!(!staging.join(&file.id).exists());
        Ok(())
    }

    async fn wait_published(publisher: &FilePublisher) -> Result<()> {
        tokio::time::timeout(TEST_WATCHDOG, async {
            while publisher.get_published_root_hashes().await?.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Result::Ok(())
        })
        .await
        .map_err(|error| Error::new(ErrorKind::UnexpectedError).with_message(error.to_string()))?
    }
}
