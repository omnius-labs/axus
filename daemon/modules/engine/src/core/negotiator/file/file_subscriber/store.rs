use std::{
    collections::HashSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use parking_lot::Mutex;
use tokio::sync::{Mutex as TokioMutex, Notify, OwnedMutexGuard, RwLock};
use tokio_util::bytes::Bytes;

use omnius_core_base::{clock::Clock, tsid::TsidProvider};
use omnius_core_omnikit::generated::omni_hash::{OmniHash, OmniHashAlgorithmType};

use crate::base::storage::KeyValueRocksdbStorage;

use super::{
    output_locks::OutputLocks,
    output_publication::{OutputPlacement, OutputPublication},
    repo::FileSubscriberRepo,
    *,
};

/// The outcome of saving a block, and whether the save completed the rank so that the decoder should run.
pub struct WrittenBlock {
    pub result: WriteBlockResult,
    pub rank_completed: bool,
}

impl WrittenBlock {
    fn new(result: WriteBlockResult, rank_completed: bool) -> Self {
        Self { result, rank_completed }
    }
}

pub struct FileSubscriberStore {
    repo: FileSubscriberRepo,
    blocks_storage: KeyValueRocksdbStorage,
    lock: RwLock<()>,
    output_locks: OutputLocks,
    finalization_lock: TokioMutex<()>,
    finalization_notify: Notify,
    sweep_needed: AtomicBool,
    sweep_notify: Notify,
    placement: Arc<dyn OutputPlacement>,
    tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>,
    clock: Arc<dyn Clock + Send + Sync>,
}

impl FileSubscriberStore {
    pub async fn open(
        state_dir: &Path,
        placement: Arc<dyn OutputPlacement>,
        tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>,
        clock: Arc<dyn Clock + Send + Sync>,
    ) -> Result<Arc<Self>> {
        let repo_dir = state_dir.join("repo");
        tokio::fs::create_dir_all(&repo_dir).await?;
        let store = Arc::new(Self {
            repo: FileSubscriberRepo::new(&repo_dir, clock.clone()).await?,
            blocks_storage: KeyValueRocksdbStorage::new(state_dir.join("blocks"), tsid_provider.clone()).await?,
            lock: RwLock::new(()),
            output_locks: OutputLocks::default(),
            finalization_lock: TokioMutex::new(()),
            finalization_notify: Notify::new(),
            sweep_needed: AtomicBool::new(false),
            sweep_notify: Notify::new(),
            placement,
            tsid_provider,
            clock,
        });
        for file in store.repo.find_finalizing_files().await? {
            if let Err(error) = store.finalize(&file.id).await {
                if *error.kind() != ErrorKind::IoError {
                    return Err(error);
                }
                warn!(?error, id = %file.id, "subscriber output recovery deferred");
            }
        }
        {
            let _guard = store.lock.write().await;
            let files = store.repo.get_committed_files().await?;
            store.sweep_blocks_locked(&files).await?;
            if let Err(error) = store.sweep_outputs_locked(&files).await {
                store.request_sweep();
                warn!(?error, "subscriber temporary output sweep deferred");
            }
        }
        Ok(store)
    }

    pub async fn subscribe(&self, root_hash: &OmniHash, file_path: &str, attrs: Option<&str>, priority: i64) -> Result<String> {
        let _guard = self.lock.read().await;
        let path = Path::new(file_path);
        let output_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| Error::new(ErrorKind::InvalidFormat).with_message("invalid output entry name"))?;
        if SubscribedFile::is_reserved_output_name(output_name) {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("output entry name is reserved for temporary subscriber output"));
        }
        let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let directory = tokio::fs::canonicalize(parent).await?;
        if !tokio::fs::metadata(&directory).await?.is_dir() {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("output parent is not a directory"));
        }
        match tokio::fs::symlink_metadata(directory.join(output_name)).await {
            Ok(_) => return Err(Error::new(ErrorKind::AlreadyExists).with_message("output entry already exists")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let output_directory = directory
            .to_str()
            .ok_or_else(|| Error::new(ErrorKind::InvalidFormat).with_message("invalid output directory"))?;
        let id = self.tsid_provider.lock().create().to_string();
        let now = self.clock.now();
        let file = SubscribedFile {
            id: id.clone(),
            root_hash: root_hash.clone(),
            output_directory: output_directory.to_string(),
            output_name: output_name.to_string(),
            rank: SubscribedFile::UNKNOWN_ROOT_RANK,
            block_count_downloaded: 0,
            block_count_total: 1,
            attrs: attrs.map(str::to_string),
            priority,
            status: SubscribedFileStatus::Downloading,
            failed_reason: None,
            created_at: now,
            updated_at: now,
        };
        let block = SubscribedBlock {
            root_hash: root_hash.clone(),
            block_hash: root_hash.clone(),
            rank: SubscribedFile::UNKNOWN_ROOT_RANK,
            index: 0,
            downloaded: false,
        };
        self.repo.insert_file_and_blocks(&file, &[block]).await?;
        Ok(id)
    }

    /// Saves a received block only when its content hashes to `block_hash`.
    /// A hash without an algorithm carries no integrity, so it never matches.
    pub async fn write_block(&self, root_hash: &OmniHash, block_hash: &OmniHash, bytes: Bytes) -> Result<WrittenBlock> {
        let _guard = self.lock.read().await;
        let rows = self.repo.find_blocks_by_root_hash_and_block_hash(root_hash, block_hash).await?;
        if rows.is_empty() || rows.iter().all(|row| row.downloaded) {
            return Ok(WrittenBlock::new(WriteBlockResult::Unneeded, false));
        }
        if block_hash.typ == OmniHashAlgorithmType::None || OmniHash::compute_hash(block_hash.typ.clone(), &bytes) != *block_hash {
            return Ok(WrittenBlock::new(WriteBlockResult::HashMismatch, false));
        }
        self.blocks_storage.put_value(util::gen_block_path(root_hash, block_hash), bytes, true).await?;
        let rank_completed = self.repo.mark_downloaded(root_hash, block_hash).await?;
        Ok(WrittenBlock::new(WriteBlockResult::Stored, rank_completed))
    }

    pub async fn get_provided_root_hashes(&self) -> Result<Vec<OmniHash>> {
        self.repo.get_provided_root_hashes().await
    }

    /// Reads a saved block of a root hash this node provides. Blocks kept only by Canceled and Failed subscriptions are not read.
    pub async fn read_provided_block(&self, root_hash: &OmniHash, block_hash: &OmniHash) -> Result<Option<Vec<u8>>> {
        let _guard = self.lock.read().await;
        if !self.repo.contains_provided_block(root_hash, block_hash).await? {
            return Ok(None);
        }
        self.blocks_storage.get_value(util::gen_block_path(root_hash, block_hash)).await
    }

    /// Which of the blocks this node provides, in one query.
    pub async fn contains_provided_blocks(&self, root_hash: &OmniHash, block_hashes: &[OmniHash]) -> Result<Vec<bool>> {
        self.repo.contains_provided_blocks(root_hash, block_hashes).await
    }

    /// The blocks to fetch of the root hash, with the rank they belong to.
    pub async fn get_missing_blocks(&self, root_hash: &OmniHash) -> Result<Vec<(OmniHash, u32)>> {
        self.repo.find_missing_blocks(root_hash).await
    }

    pub async fn cancel(&self, id: &str) -> Result<()> {
        self.repo.cancel(id).await
    }

    pub async fn remove(&self, id: &str) -> Result<()> {
        self.cancel(id).await?;
        self.discard_output(id).await?;
        let _guard = self.lock.write().await;
        let Some(file) = self.repo.find_file_by_id(id).await? else {
            return Ok(());
        };
        self.repo.delete_file(id).await?;
        if self.repo.find_file_by_root_hash(&file.root_hash).await?.is_none() {
            let prefix = format!("{}/", file.root_hash);
            let keys: Vec<_> = self.blocks_storage.get_keys()?.filter(|key| key.starts_with(prefix.as_bytes())).collect();
            for key in keys {
                if let Err(error) = self.blocks_storage.delete(key).await {
                    self.request_sweep();
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    pub async fn find_file(&self, id: &str) -> Result<Option<SubscribedFile>> {
        self.repo.find_file_by_id(id).await
    }

    pub async fn list_files(&self) -> Result<Vec<SubscribedFile>> {
        self.repo.get_committed_files().await
    }
    pub async fn next_file(&self) -> Result<Option<SubscribedFile>> {
        self.repo.find_file_by_decoding_next().await
    }
    pub async fn blocks(&self, root_hash: &OmniHash, rank: u32) -> Result<Vec<SubscribedBlock>> {
        self.repo.find_blocks_by_root_hash_and_rank(root_hash, rank).await
    }
    pub async fn get_subscribed_root_hashes(&self) -> Result<Vec<OmniHash>> {
        self.repo.get_downloading_root_hashes().await
    }

    pub async fn read_block(&self, root_hash: &OmniHash, block_hash: &OmniHash) -> Result<Option<Vec<u8>>> {
        self.blocks_storage.get_value(util::gen_block_path(root_hash, block_hash)).await
    }

    pub async fn advance_layer(&self, file: &SubscribedFile, layer: MerkleLayer) -> Result<bool> {
        let _guard = self.lock.read().await;
        let mut blocks = Vec::new();
        for (index, hash) in layer.hashes.into_iter().enumerate() {
            let downloaded = self.blocks_storage.contains_key(util::gen_block_path(&file.root_hash, &hash)).await?;
            blocks.push(SubscribedBlock {
                root_hash: file.root_hash.clone(),
                block_hash: hash,
                rank: layer.rank,
                index: index as u32,
                downloaded,
            });
        }
        let next = SubscribedFile {
            rank: layer.rank,
            block_count_total: blocks.len() as u32,
            ..file.clone()
        };
        self.repo.advance_layer(&next, &blocks).await
    }

    pub async fn create_output(&self, file: &SubscribedFile) -> Result<Option<OutputWriter>> {
        let guard = self.output_locks.get(&file.output_path()).lock_owned().await;
        if !self.repo.find_file_by_id(&file.id).await?.is_some_and(|file| file.status == SubscribedFileStatus::Decoding) {
            return Ok(None);
        }
        let result: Result<tokio::fs::File> = async {
            self.delete_temporary_output(file).await?;
            Ok(tokio::fs::OpenOptions::new().write(true).create_new(true).open(file.temporary_output_path()).await?)
        }
        .await;
        match result {
            Ok(output) => Ok(Some(OutputWriter { file: output, _guard: guard })),
            Err(error) => {
                drop(guard);
                self.fail(&file.id, &error.to_string()).await?;
                Err(error)
            }
        }
    }

    pub async fn sync_output(&self, output: &mut OutputWriter) -> Result<()> {
        use tokio::io::AsyncWriteExt as _;
        output.file.flush().await?;
        output.file.sync_all().await?;
        Ok(())
    }

    pub async fn close_output(&self, mut output: OutputWriter) -> Result<()> {
        use tokio::io::AsyncWriteExt as _;
        // cancel で write の future を抜けても、すでに始まった I/O の終了を待つ。
        output.file.flush().await?;
        Ok(())
    }

    pub async fn begin_finalizing(&self, id: &str) -> Result<bool> {
        let result = self.repo.transition(id, &SubscribedFileStatus::Decoding, &SubscribedFileStatus::Finalizing, None).await;
        // commit の成否が不明でも、再読の後にだけ配置または回収を行う。
        self.finalization_notify.notify_one();
        result
    }

    pub async fn finalizing_files(&self) -> Result<Vec<SubscribedFile>> {
        self.repo.find_finalizing_files().await
    }

    pub async fn finalization_requested(&self) {
        self.finalization_notify.notified().await;
    }

    pub async fn finalize(&self, id: &str) -> Result<()> {
        let Some(file) = self.repo.find_file_by_id(id).await? else {
            return Ok(());
        };
        let output_lock = self.output_locks.get(&file.output_path());
        let _output_guard = output_lock.lock().await;
        // Take the store-wide lock only after this destination's lock, so a
        // destination that is still being written cannot hold up the finalization
        // worker for another destination.
        let _guard = self.finalization_lock.lock().await;
        let Some(file) = self.repo.find_file_by_id(id).await? else {
            return Ok(());
        };
        if file.status != SubscribedFileStatus::Finalizing {
            return Ok(());
        }
        let directory = Path::new(&file.output_directory);
        if !tokio::fs::metadata(directory).await?.is_dir() {
            return Err(Error::new(ErrorKind::IoError).with_message("output parent is not a directory"));
        }
        let temporary = Self::entry_exists(&file.temporary_output_path()).await?;
        let destination = Self::entry_exists(&file.output_path()).await?;
        match (temporary, destination) {
            (true, true) => self.fail_finalizing(&file, "output entry already exists").await,
            (false, false) => self.fail_finalizing(&file, "temporary output is missing").await,
            (false, true) => self.complete_finalizing(&file).await,
            (true, false) => {
                let result = self.rename_output(&file).await?;
                if let Err(error) = result {
                    // ENOENT には親 directory の消失も含まれるため、先に親を確かめる。
                    if error.kind() == std::io::ErrorKind::NotFound && tokio::fs::metadata(directory).await?.is_dir() && !Self::entry_exists(&file.temporary_output_path()).await? {
                        if Self::entry_exists(&file.output_path()).await? {
                            return self.complete_finalizing(&file).await;
                        }
                        return self.fail_finalizing(&file, "temporary output is missing").await;
                    }
                    if OutputPublication::is_existing_destination(&error)
                        || OutputPublication::is_unsupported(&error)
                        || (Self::entry_exists(&file.output_path()).await? && Self::entry_exists(&file.temporary_output_path()).await?)
                    {
                        return self.fail_finalizing(&file, &error.to_string()).await;
                    }
                    return Err(error.into());
                }
                self.complete_finalizing(&file).await
            }
        }
    }

    async fn rename_output(&self, file: &SubscribedFile) -> Result<std::io::Result<()>> {
        let placement = self.placement.clone();
        let source = file.temporary_output_path();
        let destination = file.output_path();
        Ok(tokio::task::spawn_blocking(move || placement.rename(&source, &destination)).await?)
    }

    async fn complete_finalizing(&self, file: &SubscribedFile) -> Result<()> {
        let directory = std::path::PathBuf::from(&file.output_directory);
        tokio::task::spawn_blocking(move || OutputPublication::sync_directory(&directory)).await??;
        if !self
            .repo
            .transition(&file.id, &SubscribedFileStatus::Finalizing, &SubscribedFileStatus::Completed, None)
            .await?
        {
            return Err(Error::new(ErrorKind::Reject).with_message("output completion state changed"));
        }
        Ok(())
    }

    async fn fail_finalizing(&self, file: &SubscribedFile, reason: &str) -> Result<()> {
        if !self
            .repo
            .transition(&file.id, &SubscribedFileStatus::Finalizing, &SubscribedFileStatus::Failed, Some(reason))
            .await?
        {
            return Err(Error::new(ErrorKind::Reject).with_message("output finalization state changed"));
        }
        // finalize の writer lock 内で、Failed の永続化後にだけ消す。
        if let Err(error) = self.delete_abandoned_temporary_output(file).await {
            self.request_sweep();
            return Err(error);
        }
        Ok(())
    }

    pub async fn discard_output(&self, id: &str) -> Result<()> {
        let Some(file) = self.repo.find_file_by_id(id).await? else {
            return Ok(());
        };
        let output_lock = self.output_locks.get(&file.output_path());
        let _guard = output_lock.lock().await;
        let Some(file) = self.repo.find_file_by_id(id).await? else {
            return Ok(());
        };
        if matches!(file.status, SubscribedFileStatus::Finalizing | SubscribedFileStatus::Completed) {
            return Ok(());
        }
        // Only a terminal row treats a missing path as already deleted. An active
        // row keeps the destination-directory check so a vanished disk is reported.
        let result = if matches!(file.status, SubscribedFileStatus::Canceled | SubscribedFileStatus::Failed) {
            self.delete_abandoned_temporary_output(&file).await
        } else {
            self.delete_temporary_output(&file).await
        };
        if let Err(error) = result {
            self.request_sweep();
            return Err(error);
        }
        Ok(())
    }

    /// Deletes the temporary output of a Canceled or Failed row. A destination directory that no longer exists
    /// took the temporary output with it, or has it on a disk that may never return, so nothing waits for it.
    async fn delete_abandoned_temporary_output(&self, file: &SubscribedFile) -> Result<()> {
        match tokio::fs::remove_file(file.temporary_output_path()).await {
            Ok(()) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory | std::io::ErrorKind::InvalidFilename
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Clears the way for a new temporary output, so a destination directory that is gone is an error here.
    async fn delete_temporary_output(&self, file: &SubscribedFile) -> Result<()> {
        match tokio::fs::remove_file(file.temporary_output_path()).await {
            Ok(()) => Ok(()),
            Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidFilename) => {
                // 長すぎる名前は存在し得ないため、一時出力がない場合と同じに扱う。
                // 出力先の disk が外れている場合は、削除済みと判定しない。
                if !tokio::fs::metadata(&file.output_directory).await?.is_dir() {
                    return Err(Error::new(ErrorKind::IoError).with_message("output parent is not a directory"));
                }
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn entry_exists(path: &Path) -> Result<bool> {
        match tokio::fs::symlink_metadata(path).await {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub fn needs_sweep(&self) -> bool {
        self.sweep_needed.load(Ordering::Relaxed)
    }

    fn request_sweep(&self) {
        self.sweep_needed.store(true, Ordering::Relaxed);
        self.sweep_notify.notify_one();
    }

    pub async fn sweep_requested(&self) {
        self.sweep_notify.notified().await;
    }

    pub async fn sweep(&self) -> Result<()> {
        let _guard = self.lock.write().await;
        self.sweep_needed.store(false, Ordering::Relaxed);
        let result = async {
            let files = self.repo.get_committed_files().await?;
            self.sweep_blocks_locked(&files).await?;
            self.sweep_outputs_locked(&files).await
        }
        .await;
        if result.is_err() {
            self.request_sweep();
        }
        result
    }

    async fn sweep_blocks_locked(&self, files: &[SubscribedFile]) -> Result<()> {
        let roots: HashSet<_> = files.iter().map(|file| file.root_hash.to_string()).collect();
        self.blocks_storage
            .shrink(move |key| std::str::from_utf8(key).ok().and_then(|key| key.split('/').next()).is_some_and(|root| roots.contains(root)))
            .await
    }

    async fn sweep_outputs_locked(&self, files: &[SubscribedFile]) -> Result<()> {
        let mut failure = None;
        for file in files {
            if matches!(file.status, SubscribedFileStatus::Canceled | SubscribedFileStatus::Failed) {
                let output_lock = self.output_locks.get(&file.output_path());
                let _guard = output_lock.lock().await;
                if let Err(error) = self.delete_abandoned_temporary_output(file).await {
                    failure = Some(error);
                }
            }
        }
        if let Some(error) = failure {
            self.request_sweep();
            return Err(error);
        }
        Ok(())
    }

    pub async fn fail(&self, id: &str, reason: &str) -> Result<bool> {
        let changed = self
            .repo
            .transition(id, &SubscribedFileStatus::Decoding, &SubscribedFileStatus::Failed, Some(reason))
            .await?;
        self.discard_output(id).await?;
        Ok(changed)
    }
}

pub struct OutputWriter {
    pub file: tokio::fs::File,
    _guard: OwnedMutexGuard<()>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use omnius_core_base::{
        clock::{Clock, ClockUtc},
        sleeper::SleeperImpl,
        tsid::{TsidProvider, TsidProviderImpl},
    };
    use omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType;
    use parking_lot::Mutex;
    use rand::{
        SeedableRng as _,
        rngs::{ChaCha20Rng, SysRng},
    };
    use rand_core::UnwrapErr;
    use std::{sync::Arc, time::Duration};
    use testresult::TestResult;

    use crate::test_support::{RecordingSleeper, TEST_WATCHDOG};

    /// A state directory that a test can open more than once, next to the directory for the outputs.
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

        async fn open(&self) -> Result<Arc<FileSubscriberStore>> {
            self.open_with(OutputPublication).await
        }

        async fn open_with(&self, placement: impl OutputPlacement + 'static) -> Result<Arc<FileSubscriberStore>> {
            FileSubscriberStore::open(&self.path().join("state"), Arc::new(placement), self.ids.clone(), self.clock.clone()).await
        }

        async fn start_decoder(&self, store: &Arc<FileSubscriberStore>) -> Result<Arc<TaskDecoder>> {
            TaskDecoder::new(store.clone(), self.clock.clone(), Arc::new(SleeperImpl)).await
        }

        fn path(&self) -> &Path {
            self.dir.path()
        }

        fn output(&self) -> std::path::PathBuf {
            self.path().join("output")
        }
    }

    /// Runs the given function in place of the rename of the OS.
    struct FakePlacement<F>(F);

    impl<F: Fn(&Path, &Path) -> std::io::Result<()> + Send + Sync> OutputPlacement for FakePlacement<F> {
        fn rename(&self, source: &Path, destination: &Path) -> std::io::Result<()> {
            (self.0)(source, destination)
        }
    }

    async fn rank_zero_subscription(store: &FileSubscriberStore, output: &Path, content: &'static [u8]) -> TestResult<String> {
        let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, output.to_str().unwrap().as_bytes());
        let hash = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, content);
        let id = store.subscribe(&root, output.to_str().unwrap(), None, 0).await?;
        store.write_block(&root, &root, Bytes::copy_from_slice(output.to_str().unwrap().as_bytes())).await?;
        let file = store.find_file(&id).await?.unwrap();
        store
            .advance_layer(
                &file,
                MerkleLayer {
                    rank: 0,
                    hashes: vec![hash.clone()],
                },
            )
            .await?;
        store.write_block(&root, &hash, Bytes::from_static(content)).await?;
        Ok(id)
    }

    async fn write_temporary(store: &FileSubscriberStore, id: &str, bytes: &[u8]) -> TestResult {
        use tokio::io::AsyncWriteExt as _;
        let file = store.find_file(id).await?.unwrap();
        let mut writer = store.create_output(&file).await?.unwrap();
        writer.file.write_all(bytes).await?;
        store.sync_output(&mut writer).await?;
        Ok(())
    }

    /// Subscribes to `output` and stops right before its placement.
    async fn finalizing_subscription(store: &FileSubscriberStore, output: &Path, content: &'static [u8]) -> TestResult<String> {
        let id = rank_zero_subscription(store, output, content).await?;
        write_temporary(store, &id, content).await?;
        assert!(store.begin_finalizing(&id).await?);
        Ok(id)
    }

    async fn status(store: &FileSubscriberStore, id: &str) -> TestResult<SubscribedFileStatus> {
        Ok(store.find_file(id).await?.ok_or("the subscription is missing")?.status)
    }

    async fn wait_status(store: &FileSubscriberStore, id: &str, status: SubscribedFileStatus) -> TestResult {
        tokio::time::timeout(TEST_WATCHDOG, async {
            while store.find_file(id).await?.unwrap().status != status {
                tokio::task::yield_now().await;
            }
            Result::Ok(())
        })
        .await??;
        Ok(())
    }

    // Data corruption: leftover output of an earlier attempt must not end up in the file.
    #[tokio::test]
    async fn create_output_replaces_a_stale_temporary() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let id = rank_zero_subscription(&store, &fixture.output(), b"content").await?;
        let file = store.find_file(&id).await?.unwrap();
        assert_eq!(file.temporary_output_path().file_name().unwrap().to_str().unwrap(), format!(".output.axus-{id}.part"));
        tokio::fs::write(file.temporary_output_path(), b"stale partial").await?;

        let writer = store.create_output(&file).await?.unwrap();

        assert_eq!(writer.file.metadata().await?.len(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn a_completed_output_keeps_its_destination_taken_until_the_file_is_deleted() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let output = fixture.output();
        let id = finalizing_subscription(&store, &output, b"content").await?;
        store.finalize(&id).await?;
        let file = store.find_file(&id).await?.unwrap();
        assert!(file.status == SubscribedFileStatus::Completed);
        assert_eq!(tokio::fs::read(&output).await?, b"content");
        assert!(!file.temporary_output_path().exists());

        assert!(store.subscribe(&file.root_hash, output.to_str().unwrap(), None, 0).await.is_err());
        tokio::fs::remove_file(&output).await?;
        store.subscribe(&file.root_hash, output.to_str().unwrap(), None, 0).await?;
        Ok(())
    }

    // The entries can change between the check of `finalize` and the rename, and an external entry must survive that race.
    #[tokio::test]
    async fn a_placement_that_cannot_succeed_fails_without_touching_an_external_entry() -> TestResult {
        type Rename = fn(&Path, &Path) -> std::io::Result<()>;
        let cases: [(&str, Rename, Option<&[u8]>); 4] = [
            (
                "an external entry appears before the rename",
                |source, destination| {
                    std::fs::write(destination, b"external")?;
                    OutputPublication.rename(source, destination)
                },
                Some(b"external"),
            ),
            ("the external entry is gone after the rename", |_, _| Err(std::io::ErrorKind::AlreadyExists.into()), None),
            (
                "the temporary output is gone before the rename",
                |source, destination| {
                    std::fs::remove_file(source)?;
                    OutputPublication.rename(source, destination)
                },
                None,
            ),
            ("the file system cannot rename without replacing", |_, _| Err(std::io::ErrorKind::Unsupported.into()), None),
        ];
        for (name, rename, expected) in cases {
            let fixture = Fixture::new()?;
            let store = fixture.open_with(FakePlacement(rename)).await?;
            let id = finalizing_subscription(&store, &fixture.output(), b"content").await?;

            store.finalize(&id).await?;

            let file = store.find_file(&id).await?.unwrap();
            assert!(file.status == SubscribedFileStatus::Failed, "{name}");
            assert!(!file.temporary_output_path().exists(), "{name}");
            assert_eq!(std::fs::read(fixture.output()).ok().as_deref(), expected, "{name}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_canceled_row_cannot_finalize_and_leaves_an_external_entry() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let output = fixture.output();
        let id = rank_zero_subscription(&store, &output, b"content").await?;
        write_temporary(&store, &id, b"content").await?;
        tokio::fs::write(&output, b"external").await?;
        store.cancel(&id).await?;

        assert!(!store.begin_finalizing(&id).await?);
        store.discard_output(&id).await?;

        assert_eq!(tokio::fs::read(&output).await?, b"external");
        assert!(!store.find_file(&id).await?.unwrap().temporary_output_path().exists());
        Ok(())
    }

    // The caller of `begin_finalizing` can see an error although the row is already Finalizing, and then tries to fail and discard it.
    #[tokio::test]
    async fn a_finalizing_row_keeps_its_temporary_output_and_destination() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let output = fixture.output();
        let id = finalizing_subscription(&store, &output, b"content").await?;

        assert!(!store.fail(&id, "unknown commit outcome").await?);
        store.discard_output(&id).await?;
        assert!(store.cancel(&id).await.is_err());
        assert!(store.remove(&id).await.is_err());

        let file = store.find_file(&id).await?.unwrap();
        assert!(file.status == SubscribedFileStatus::Finalizing);
        assert!(file.temporary_output_path().exists());
        assert!(store.subscribe(&file.root_hash, output.to_str().unwrap(), None, 0).await.is_err());
        store.finalize(&id).await?;
        assert_eq!(tokio::fs::read(&output).await?, b"content");
        Ok(())
    }

    // Data loss: a cleanup that fails must keep the row until its temporary output is gone, and must not touch the file at the destination.
    #[tokio::test]
    async fn a_failed_cleanup_keeps_the_canceled_row_until_a_sweep_deletes_the_temporary() -> TestResult {
        for remove in [false, true] {
            let fixture = Fixture::new()?;
            let store = fixture.open().await?;
            let output = fixture.output();
            let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");
            let id = store.subscribe(&root, output.to_str().unwrap(), None, 0).await?;
            let temporary = store.find_file(&id).await?.unwrap().temporary_output_path();
            // A directory in its place cannot be deleted as a file.
            tokio::fs::create_dir(&temporary).await?;
            tokio::fs::write(&output, b"external").await?;

            let subscriber = FileSubscriber {
                store: store.clone(),
                task_decoder: fixture.start_decoder(&store).await?,
            };
            let result = if remove { subscriber.remove(&id).await } else { subscriber.cancel(&id).await };
            subscriber.shutdown().await;
            assert!(result.is_err(), "remove: {remove}");
            assert!(status(&store, &id).await? == SubscribedFileStatus::Canceled, "remove: {remove}");

            tokio::fs::remove_dir(&temporary).await?;
            tokio::fs::write(&temporary, b"partial").await?;
            store.sweep().await?;
            assert!(!temporary.exists(), "remove: {remove}");
            assert_eq!(tokio::fs::read(&output).await?, b"external", "remove: {remove}");
            if remove {
                store.remove(&id).await?;
                assert!(store.find_file(&id).await?.is_none());
            }
        }
        Ok(())
    }

    // Data corruption: decoding has to start over after a crash, or the output would mix old and new content.
    #[tokio::test]
    async fn reopen_with_a_partial_temporary_restarts_decoding() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let id = rank_zero_subscription(&store, &fixture.output(), b"content").await?;
        write_temporary(&store, &id, b"partial").await?;
        drop(store);

        let store = fixture.open().await?;
        let file = store.find_file(&id).await?.unwrap();
        assert!(file.status == SubscribedFileStatus::Decoding);
        assert!(!fixture.output().exists());
        let task = fixture.start_decoder(&store).await?;
        wait_status(&store, &id, SubscribedFileStatus::Completed).await?;
        task.shutdown().await;

        assert_eq!(tokio::fs::read(fixture.output()).await?, b"content");
        assert!(!file.temporary_output_path().exists());
        Ok(())
    }

    // Data loss: an output that is reported as complete before it is renamed and synced can be lost.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_output_stays_finalizing_until_the_rename_and_the_directory_sync_succeed() -> TestResult {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt as _};
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let parent = fixture.path().join("parent");
        tokio::fs::create_dir(&parent).await?;
        let output = parent.join("output");
        let id = finalizing_subscription(&store, &output, b"content").await?;

        // The rename needs write access, and the sync needs read access to open the directory.
        for (mode, placed) in [(0o500, false), (0o300, true)] {
            tokio::fs::set_permissions(&parent, Permissions::from_mode(mode)).await?;
            assert!(store.finalize(&id).await.is_err(), "{mode:o}");
            assert!(status(&store, &id).await? == SubscribedFileStatus::Finalizing, "{mode:o}");
            assert_eq!(output.exists(), placed, "{mode:o}");
        }

        tokio::fs::set_permissions(&parent, Permissions::from_mode(0o700)).await?;
        store.finalize(&id).await?;
        assert!(status(&store, &id).await? == SubscribedFileStatus::Completed);
        assert_eq!(tokio::fs::read(&output).await?, b"content");
        Ok(())
    }

    // Concurrency: a decoder that waits for a retry must not block cancel, remove, or shutdown.
    #[tokio::test]
    async fn the_decoder_retries_a_finalization_with_backoff_until_shutdown() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let parent = fixture.path().join("parent");
        let unavailable = fixture.path().join("unavailable");
        tokio::fs::create_dir(&parent).await?;
        let output = parent.join("output");
        let id = finalizing_subscription(&store, &output, b"content").await?;
        tokio::fs::rename(&parent, &unavailable).await?;

        let sleeper = Arc::new(RecordingSleeper::new());
        let task = TaskDecoder::new(store.clone(), fixture.clock.clone(), sleeper.clone()).await?;
        for count in 1..=3 {
            sleeper.wait_count(count).await?;
            if count != 3 {
                sleeper.resume_one();
            }
        }
        assert_eq!(sleeper.durations(), [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)]);

        // The decoder now sleeps until the test resumes it, so these calls would hang if they waited for it.
        let subscriber = FileSubscriber {
            store: store.clone(),
            task_decoder: task,
        };
        assert!(tokio::time::timeout(TEST_WATCHDOG, subscriber.cancel(&id)).await?.is_err());
        assert!(tokio::time::timeout(TEST_WATCHDOG, subscriber.remove(&id)).await?.is_err());
        tokio::time::timeout(TEST_WATCHDOG, subscriber.shutdown()).await?;
        assert!(status(&store, &id).await? == SubscribedFileStatus::Finalizing);

        tokio::fs::rename(&unavailable, &parent).await?;
        let task = fixture.start_decoder(&store).await?;
        wait_status(&store, &id, SubscribedFileStatus::Completed).await?;
        task.shutdown().await;
        assert_eq!(tokio::fs::read(&output).await?, b"content");
        Ok(())
    }

    // Concurrency: the background task has to keep retrying the sweep and still shut down, and only the store shows that the sweep is done.
    #[tokio::test]
    async fn the_decoder_retries_a_sweep_with_backoff() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let id = rank_zero_subscription(&store, &fixture.output(), b"content").await?;
        let temporary = store.find_file(&id).await?.unwrap().temporary_output_path();
        tokio::fs::create_dir(&temporary).await?;
        store.cancel(&id).await?;
        assert!(store.discard_output(&id).await.is_err());

        let sleeper = Arc::new(RecordingSleeper::new());
        let task = TaskDecoder::new(store.clone(), fixture.clock.clone(), sleeper.clone()).await?;
        for count in 1..=3 {
            sleeper.wait_count(count).await?;
            if count == 3 {
                tokio::fs::remove_dir(&temporary).await?;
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

    // Concurrency: the lock of one destination must not stop another.
    #[tokio::test]
    async fn a_writer_of_one_destination_does_not_block_the_finalization_of_another() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let writing = rank_zero_subscription(&store, &fixture.path().join("writing"), b"writing").await?;
        let writer = store.create_output(&store.find_file(&writing).await?.unwrap()).await?.unwrap();
        assert!(store.begin_finalizing(&writing).await?);

        let mut waiting = std::pin::pin!(store.finalize(&writing));
        let finish_another = async {
            let finishing = finalizing_subscription(&store, &fixture.path().join("finishing"), b"finishing").await?;
            store.finalize(&finishing).await?;
            assert!(status(&store, &finishing).await? == SubscribedFileStatus::Completed);
            TestResult::Ok(())
        };
        tokio::select! {
            biased;
            _ = &mut waiting => panic!("finalized an output that is still being written"),
            result = tokio::time::timeout(TEST_WATCHDOG, finish_another) => result??,
        }

        drop(writer);
        waiting.await?;
        assert!(status(&store, &writing).await? == SubscribedFileStatus::Completed);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stopping_a_decode_deletes_the_partial_output_and_leaves_an_external_entry() -> TestResult {
        for remove in [false, true] {
            interrupt_decode(remove).await?;
        }
        Ok(())
    }

    // Data loss: a decoding that fails must not touch the file that is already at the destination.
    #[tokio::test]
    async fn decode_failure_preserves_external_output_and_discards_only_temporary() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let output = fixture.output();
        let id = rank_zero_subscription(&store, &output, b"content").await?;
        let file = store.find_file(&id).await?.unwrap();
        let hash = store.blocks(&file.root_hash, 0).await?[0].block_hash.clone();
        store.blocks_storage.delete(util::gen_block_path(&file.root_hash, &hash)).await?;
        tokio::fs::write(&output, b"external").await?;
        let task = fixture.start_decoder(&store).await?;
        wait_status(&store, &id, SubscribedFileStatus::Failed).await?;
        task.shutdown().await;
        assert_eq!(tokio::fs::read(&output).await?, b"external");
        assert!(!file.temporary_output_path().exists());
        Ok(())
    }

    // Data corruption: the stored row has to record the failure, or it would claim the destination forever.
    #[tokio::test]
    async fn too_long_temporary_name_records_failed_and_releases_reservation() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let output = fixture.path().join("x".repeat(250));
        let id = rank_zero_subscription(&store, &output, b"content").await?;
        let file = store.find_file(&id).await?.unwrap();
        let error = tokio::fs::remove_file(file.temporary_output_path()).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidFilename);
        assert!(store.create_output(&file).await.is_err());
        assert!(store.find_file(&id).await?.unwrap().status == SubscribedFileStatus::Failed);
        assert!(!output.exists());
        store.subscribe(&file.root_hash, output.to_str().unwrap(), None, 0).await?;
        store.sweep().await?;
        assert!(!store.needs_sweep());
        store.remove(&id).await?;
        assert!(store.find_file(&id).await?.is_none());
        assert!(!store.needs_sweep());
        Ok(())
    }

    // Data corruption: a row and its blocks have to go together, or the store would hold blocks that no row refers to.
    #[tokio::test]
    async fn completed_cancel_and_remove_succeed_after_output_directory_is_deleted() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let directory = fixture.path().join("output-directory");
        tokio::fs::create_dir(&directory).await?;
        let output = directory.join("output");
        let id = rank_zero_subscription(&store, &output, b"content").await?;
        write_temporary(&store, &id, b"content").await?;
        assert!(store.begin_finalizing(&id).await?);
        store.finalize(&id).await?;
        assert!(store.find_file(&id).await?.unwrap().status == SubscribedFileStatus::Completed);
        tokio::fs::remove_dir_all(&directory).await?;
        let task_decoder = fixture.start_decoder(&store).await?;
        let subscriber = FileSubscriber {
            store: store.clone(),
            task_decoder,
        };
        let canceled = subscriber.cancel(&id).await;
        assert!(store.find_file(&id).await?.unwrap().status == SubscribedFileStatus::Completed);
        let removed = subscriber.remove(&id).await;
        subscriber.shutdown().await;
        canceled?;
        removed?;
        assert!(store.find_file(&id).await?.is_none());
        assert!(store.blocks_storage.get_keys()?.next().is_none());
        assert!(!store.needs_sweep());
        Ok(())
    }

    // Data loss: a sweep must not delete a file that the store does not own.
    #[tokio::test]
    async fn sweep_preserves_unowned_temporary_and_active_output() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let id = rank_zero_subscription(&store, &fixture.output(), b"content").await?;
        write_temporary(&store, &id, b"content").await?;
        let file = store.find_file(&id).await?.unwrap();
        let unowned = fixture.path().join(".output.axus-missing.part");
        tokio::fs::write(&unowned, b"unowned").await?;
        store.sweep().await?;
        assert!(file.temporary_output_path().exists());
        assert!(unowned.exists());
        store.fail(&id, "decode failed").await?;
        tokio::fs::write(file.temporary_output_path(), b"late partial").await?;
        store.sweep().await?;
        assert!(!file.temporary_output_path().exists());
        assert!(unowned.exists());
        Ok(())
    }

    #[tokio::test]
    async fn reopen_recovers_all_finalizing_entry_combinations() -> TestResult {
        for (temporary, destination) in [(true, false), (true, true), (false, true), (false, false)] {
            let fixture = Fixture::new()?;
            let output = fixture.output();
            let store = fixture.open().await?;
            let id = rank_zero_subscription(&store, &output, b"content").await?;
            let file = store.find_file(&id).await?.unwrap();
            if temporary {
                write_temporary(&store, &id, b"content").await?;
            }
            if destination {
                tokio::fs::write(&output, b"external").await?;
            }
            store.begin_finalizing(&id).await?;
            drop(store);
            let store = fixture.open().await?;
            let expected = if temporary != destination {
                SubscribedFileStatus::Completed
            } else {
                SubscribedFileStatus::Failed
            };
            assert!(
                store.find_file(&id).await?.unwrap().status == expected,
                "temporary: {temporary}, destination: {destination}"
            );
            assert!(!file.temporary_output_path().exists(), "temporary: {temporary}, destination: {destination}");
            if destination {
                assert_eq!(tokio::fs::read(&output).await?, b"external", "temporary: {temporary}, destination: {destination}");
            } else if temporary {
                assert_eq!(tokio::fs::read(&output).await?, b"content", "temporary: {temporary}, destination: {destination}");
            } else {
                assert!(!output.exists(), "temporary: {temporary}, destination: {destination}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn unavailable_parent_defers_only_its_subscription_on_open() -> TestResult {
        let fixture = Fixture::new()?;
        let parent = fixture.path().join("parent");
        tokio::fs::create_dir(&parent).await?;
        let output = parent.join("output");
        let store = fixture.open().await?;
        let id = rank_zero_subscription(&store, &output, b"content").await?;
        write_temporary(&store, &id, b"content").await?;
        store.begin_finalizing(&id).await?;
        tokio::fs::rename(&parent, fixture.path().join("unavailable")).await?;
        drop(store);
        let store = fixture.open().await?;
        assert!(store.find_file(&id).await?.unwrap().status == SubscribedFileStatus::Finalizing);
        let other_output = fixture.path().join("other");
        let other_id = rank_zero_subscription(&store, &other_output, b"other content").await?;
        write_temporary(&store, &other_id, b"other content").await?;
        store.begin_finalizing(&other_id).await?;
        store.finalize(&other_id).await?;
        assert_eq!(tokio::fs::read(other_output).await?, b"other content");
        tokio::fs::rename(fixture.path().join("unavailable"), &parent).await?;
        store.finalize(&id).await?;
        assert_eq!(tokio::fs::read(output).await?, b"content");
        Ok(())
    }

    #[tokio::test]
    async fn vanished_directory_stops_the_sweep_and_a_later_startup_sweep_deletes_the_temporary() -> TestResult {
        let fixture = Fixture::new()?;
        let parent = fixture.path().join("parent");
        let unavailable = fixture.path().join("unavailable");
        tokio::fs::create_dir(&parent).await?;
        let store = fixture.open().await?;
        let id = rank_zero_subscription(&store, &parent.join("output"), b"content").await?;
        write_temporary(&store, &id, b"content").await?;
        let file = store.find_file(&id).await?.unwrap();
        store.cancel(&id).await?;
        tokio::fs::rename(&parent, &unavailable).await?;
        store.sweep().await?;
        assert!(!store.needs_sweep());
        drop(store);
        tokio::fs::rename(&unavailable, &parent).await?;
        let store = fixture.open().await?;
        let sleeper = Arc::new(RecordingSleeper::new());
        let task = TaskDecoder::new(store.clone(), fixture.clock.clone(), sleeper).await?;
        tokio::time::timeout(TEST_WATCHDOG, async {
            while store.needs_sweep() || file.temporary_output_path().exists() {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        task.shutdown().await;
        assert!(store.find_file(&id).await?.unwrap().status == SubscribedFileStatus::Canceled);
        assert!(!file.temporary_output_path().exists());
        assert!(!file.output_path().exists());
        Ok(())
    }

    #[tokio::test]
    async fn remove_of_canceled_and_failed_rows_succeeds_after_vanished_directory() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let parent = fixture.path().join("parent");
        tokio::fs::create_dir(&parent).await?;
        let canceled = rank_zero_subscription(&store, &parent.join("canceled"), b"content").await?;
        write_temporary(&store, &canceled, b"content").await?;
        store.cancel(&canceled).await?;
        let failed = rank_zero_subscription(&store, &parent.join("failed"), b"content").await?;
        store.fail(&failed, "failure").await?;
        tokio::fs::remove_dir_all(&parent).await?;
        store.remove(&canceled).await?;
        store.remove(&failed).await?;
        assert!(store.find_file(&canceled).await?.is_none());
        assert!(store.find_file(&failed).await?.is_none());
        assert!(!store.needs_sweep());
        Ok(())
    }

    #[tokio::test]
    async fn discard_output_of_a_decoding_row_reports_a_vanished_directory() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let parent = fixture.path().join("parent");
        tokio::fs::create_dir(&parent).await?;
        let id = rank_zero_subscription(&store, &parent.join("file"), b"content").await?;
        let file = store.find_file(&id).await?.unwrap();
        let writer = store.create_output(&file).await?.unwrap();
        drop(writer);
        tokio::fs::remove_dir_all(&parent).await?;

        assert!(store.discard_output(&id).await.is_err());
        store.fail(&id, "vanished directory").await?;
        store.discard_output(&id).await?;
        Ok(())
    }

    #[tokio::test]
    async fn subscribe_rejects_reserved_names_but_accepts_similar_names() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");
        for name in [".output.axus-0.000000000.aa.part", ".output.AXUS-0.000000000.AA.PART", ".output.AxUs-0.000000000.aA.Part"] {
            let reserved = fixture.path().join(name);
            let error = store.subscribe(&root, reserved.to_str().unwrap(), None, 0).await.unwrap_err();
            assert_eq!(*error.kind(), ErrorKind::InvalidFormat);
            assert!(error.to_string().contains("reserved"));
            assert!(!reserved.exists());
        }
        for name in [
            "output.axus-0.000000000.00.part",
            ".output.axus-0.000000000.00.parts",
            ".output.axus-0.00000000.00.part",
            ".output.axus-0.000000000.gg.part",
            ".output.axus-name.part",
        ] {
            store.subscribe(&root, fixture.path().join(name).to_str().unwrap(), None, 0).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn subscribe_rejects_another_subscriptions_temporary_output() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");
        let id = store.subscribe(&root, fixture.path().join("foo").to_str().unwrap(), None, 0).await?;
        let file = store.find_file(&id).await?.unwrap();
        let error = store.subscribe(&root, file.temporary_output_path().to_str().unwrap(), None, 0).await.unwrap_err();
        assert_eq!(*error.kind(), ErrorKind::InvalidFormat);
        assert!(error.to_string().contains("reserved"));
        assert!(store.find_file(&id).await?.unwrap().status == SubscribedFileStatus::Downloading);
        assert!(!file.temporary_output_path().exists());
        Ok(())
    }

    #[tokio::test]
    async fn subscribe_rejects_existing_file_and_directory() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");
        let output = fixture.path().join("file");
        tokio::fs::write(&output, b"original").await?;
        assert!(store.subscribe(&root, output.to_str().unwrap(), None, 0).await.is_err());
        assert_eq!(tokio::fs::read(&output).await?, b"original");
        let output = fixture.path().join("directory");
        tokio::fs::create_dir(&output).await?;
        tokio::fs::write(output.join("child"), b"original").await?;
        assert!(store.subscribe(&root, output.to_str().unwrap(), None, 0).await.is_err());
        assert_eq!(tokio::fs::read(output.join("child")).await?, b"original");
        assert!(store.repo.get_committed_files().await?.is_empty());
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn subscribe_rejects_symlink_and_dangling_symlink() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");
        let target = fixture.path().join("target");
        tokio::fs::write(&target, b"original").await?;
        for name in ["link", "dangling"] {
            let output = fixture.path().join(name);
            let destination = if name == "link" { target.clone() } else { fixture.path().join("missing") };
            std::os::unix::fs::symlink(&destination, &output)?;
            assert!(store.subscribe(&root, output.to_str().unwrap(), None, 0).await.is_err());
            assert_eq!(tokio::fs::read_link(&output).await?, destination);
        }
        assert_eq!(tokio::fs::read(&target).await?, b"original");
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn subscribe_resolves_parent_before_reserving_output() -> TestResult {
        let fixture = Fixture::new()?;
        let parent = fixture.path().join("parent");
        tokio::fs::create_dir(&parent).await?;
        let alias = fixture.path().join("alias");
        std::os::unix::fs::symlink(&parent, &alias)?;
        let store = fixture.open().await?;
        let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");
        let id = store.subscribe(&root, alias.join("output").to_str().unwrap(), None, 0).await?;
        let file = store.find_file(&id).await?.unwrap();
        assert_eq!(file.output_directory, tokio::fs::canonicalize(&parent).await?.to_str().unwrap());
        assert!(store.subscribe(&root, parent.join("output").to_str().unwrap(), None, 0).await.is_err());
        store.cancel(&id).await?;
        store.subscribe(&root, parent.join("output").to_str().unwrap(), None, 0).await?;
        Ok(())
    }

    // Compatibility: received blocks and progress are read again after a restart.
    #[tokio::test]
    async fn downloaded_progress_survives_reopen_with_block() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");
        let id = store.subscribe(&root, "output", None, 0).await?;
        assert!(store.write_block(&root, &root, Bytes::from_static(b"root")).await?.rank_completed);
        drop(store);
        let store = fixture.open().await?;
        let file = store.find_file(&id).await?.unwrap();
        assert_eq!(file.block_count_downloaded, 1);
        assert!(file.status == SubscribedFileStatus::Decoding);
        assert!(store.blocks(&root, SubscribedFile::UNKNOWN_ROOT_RANK).await?[0].downloaded);
        assert_eq!(store.read_block(&root, &root).await?, Some(b"root".to_vec()));
        Ok(())
    }

    // Data loss: subscriptions share the blocks of one root hash, and removing one must not delete them.
    #[tokio::test]
    async fn duplicate_subscriptions_share_progress_and_remove() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");
        let first = store.subscribe(&root, "a", None, 0).await?;
        let second = store.subscribe(&root, "b", None, 0).await?;
        assert_eq!(store.get_subscribed_root_hashes().await?, vec![root.clone()]);
        assert!(store.write_block(&root, &root, Bytes::from_static(b"root")).await?.rank_completed);
        for id in [&first, &second] {
            let file = store.find_file(id).await?.unwrap();
            assert!(file.status == SubscribedFileStatus::Decoding);
            assert_eq!(file.block_count_downloaded, 1);
        }
        assert!(store.get_subscribed_root_hashes().await?.is_empty());
        let third = store.subscribe(&root, "c", None, 0).await?;
        assert!(store.find_file(&third).await?.unwrap().status == SubscribedFileStatus::Decoding);
        assert!(store.blocks(&root, SubscribedFile::UNKNOWN_ROOT_RANK).await?[0].downloaded);
        store.cancel(&first).await?;
        assert!(!store.fail(&first, "late failure").await?);
        assert!(!store.begin_finalizing(&first).await?);
        assert!(store.find_file(&first).await?.unwrap().status == SubscribedFileStatus::Canceled);
        assert!(
            !store
                .advance_layer(&store.find_file(&first).await?.unwrap(), MerkleLayer { rank: 0, hashes: vec![] })
                .await?
        );
        let stale = store.find_file(&first).await?.unwrap();
        store.remove(&first).await?;
        assert!(store.read_block(&root, &root).await?.is_some());
        assert!(!store.fail(&first, "late failure").await?);
        store.remove(&second).await?;
        store.remove(&third).await?;
        assert!(store.blocks(&root, SubscribedFile::UNKNOWN_ROOT_RANK).await?.is_empty());
        assert!(store.read_block(&root, &root).await?.is_none());
        assert!(!store.advance_layer(&stale, MerkleLayer { rank: 0, hashes: vec![] }).await?);
        Ok(())
    }

    // Data loss: a restart must delete only the blocks that no row refers to.
    #[tokio::test]
    async fn reopen_removes_orphan_keys_and_preserves_referenced_blocks() -> TestResult {
        let fixture = Fixture::new()?;
        let store = fixture.open().await?;
        let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");
        let orphan = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"orphan");
        store.subscribe(&root, "a", None, 0).await?;
        store.write_block(&root, &root, Bytes::from_static(b"root")).await?;
        store
            .blocks_storage
            .put_value(util::gen_block_path(&orphan, &orphan), Bytes::from_static(b"orphan"), true)
            .await?;
        drop(store);
        let store = fixture.open().await?;
        assert!(store.read_block(&root, &root).await?.is_some());
        assert!(store.read_block(&orphan, &orphan).await?.is_none());
        Ok(())
    }

    async fn interrupt_decode(remove: bool) -> TestResult {
        let fixture = Fixture::new()?;
        let output = fixture.output();
        let store = fixture.open().await?;
        let bytes = Bytes::from(vec![7; 8192]);
        let hash = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, &bytes);
        let root = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");
        let id = store.subscribe(&root, output.to_str().unwrap(), None, 0).await?;
        store.write_block(&root, &root, Bytes::from_static(b"root")).await?;
        let file = store.find_file(&id).await?.unwrap();
        store
            .advance_layer(
                &file,
                MerkleLayer {
                    rank: 0,
                    hashes: vec![hash.clone(); 8192],
                },
            )
            .await?;
        store.write_block(&root, &hash, bytes).await?;
        let task_decoder = fixture.start_decoder(&store).await?;
        let temporary = store.find_file(&id).await?.unwrap().temporary_output_path();
        let subscriber = FileSubscriber { store, task_decoder };
        tokio::time::timeout(TEST_WATCHDOG, async {
            loop {
                if tokio::fs::metadata(&temporary).await.is_ok_and(|meta| meta.len() > 0) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert!(subscriber.store.find_file(&id).await?.unwrap().status == SubscribedFileStatus::Decoding);
        tokio::fs::write(&output, b"external").await?;
        if remove {
            subscriber.remove(&id).await?;
        } else {
            subscriber.cancel(&id).await?;
        }
        subscriber.shutdown().await;
        assert_eq!(tokio::fs::read(&output).await?, b"external", "remove: {remove}");
        assert!(!temporary.exists(), "remove: {remove}");
        if remove {
            assert!(subscriber.store.find_file(&id).await?.is_none());
            assert!(subscriber.store.blocks_storage.get_keys()?.next().is_none());
        } else {
            assert!(subscriber.store.find_file(&id).await?.unwrap().status == SubscribedFileStatus::Canceled);
            assert!(subscriber.store.read_block(&root, &hash).await?.is_some());
        }
        Ok(())
    }
}
