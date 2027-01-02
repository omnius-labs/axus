use std::{path::Path, sync::Arc};

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio_util::bytes::Bytes;

use omnius_core_base::{clock::Clock, sleeper::Sleeper, tsid::TsidProvider};
use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::{base::lifecycle::Shutdown, model::SubscribedFileRemoveResult, prelude::*};

use self::{
    output_placement::FileOutputPlacement, store::FileSubscriberStore, subscribed_file_record::SubscribedFileRecord, task_decoder::TaskDecoder,
    write_block_result::WriteBlockResult,
};

mod output_locks;
mod output_placement;
mod repo;
mod store;
pub(crate) mod subscribed_file_record;
mod task_decoder;
mod util;
pub(crate) mod write_block_result;

pub struct FileSubscriber {
    store: Arc<FileSubscriberStore>,
    task_decoder: Arc<TaskDecoder>,
}

#[async_trait]
impl Shutdown for FileSubscriber {
    async fn shutdown(&self) {
        self.task_decoder.shutdown().await;
    }
}

#[allow(unused)]
impl FileSubscriber {
    pub async fn new(
        state_dir: &Path,
        tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>,
        clock: Arc<dyn Clock + Send + Sync>,
        sleeper: Arc<dyn Sleeper + Send + Sync>,
    ) -> Result<Arc<Self>> {
        let store = FileSubscriberStore::open(state_dir, Arc::new(FileOutputPlacement), tsid_provider, clock.clone()).await?;
        let task_decoder = TaskDecoder::new(store.clone(), clock, sleeper).await?;
        Ok(Arc::new(Self { store, task_decoder }))
    }
    pub async fn subscribe(&self, root_hash: &OmniHash, file_path: &str, attrs: Option<&str>, priority: i64) -> Result<String> {
        let id = self.store.subscribe(root_hash, file_path, attrs, priority).await?;
        self.task_decoder.wake();
        Ok(id)
    }
    /// Stops the work and returns the subscribed file after the request. One that is Finalizing or has ended is unchanged.
    pub async fn cancel(&self, id: &str) -> Result<Option<SubscribedFileRecord>> {
        let Some(file) = self.store.cancel(id).await? else {
            return Ok(None);
        };
        if !file.status.is_active() {
            self.task_decoder.cancel(id).await;
            self.store.discard_output(id).await?;
        }
        Ok(Some(file))
    }
    pub async fn remove(&self, id: &str) -> Result<SubscribedFileRemoveResult> {
        // The decoder of a canceled row can still be running when the cancel was interrupted. An active row keeps its decoder.
        if self.store.find_file(id).await?.is_some_and(|file| !file.status.is_active()) {
            self.task_decoder.cancel(id).await;
        }
        self.store.remove(id).await
    }
    pub async fn write_block(&self, root_hash: &OmniHash, block_hash: &OmniHash, bytes: Bytes) -> Result<WriteBlockResult> {
        let written = self.store.write_block(root_hash, block_hash, bytes).await?;
        if written.rank_completed {
            self.task_decoder.wake();
        }
        Ok(written.result)
    }
    pub async fn find_file(&self, id: &str) -> Result<Option<SubscribedFileRecord>> {
        self.store.find_file(id).await
    }

    pub async fn list_files(&self) -> Result<Vec<SubscribedFileRecord>> {
        self.store.list_files().await
    }
    pub async fn get_provided_root_hashes(&self) -> Result<Vec<OmniHash>> {
        self.store.get_provided_root_hashes().await
    }
    pub async fn read_provided_block(&self, root_hash: &OmniHash, block_hash: &OmniHash) -> Result<Option<Vec<u8>>> {
        self.store.read_provided_block(root_hash, block_hash).await
    }
    pub async fn contains_provided_blocks(&self, root_hash: &OmniHash, block_hashes: &[OmniHash]) -> Result<Vec<bool>> {
        self.store.contains_provided_blocks(root_hash, block_hashes).await
    }

    /// The blocks to fetch of the root hash, with the rank they belong to.
    pub async fn get_missing_blocks(&self, root_hash: &OmniHash) -> Result<Vec<(OmniHash, u32)>> {
        self.store.get_missing_blocks(root_hash).await
    }
    pub async fn get_subscribed_root_hashes(&self) -> Result<Vec<OmniHash>> {
        self.store.get_subscribed_root_hashes().await
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc, time::Duration};

    use parking_lot::Mutex;
    use rand::{
        SeedableRng as _,
        rngs::{ChaCha20Rng, SysRng},
    };
    use rand_core::UnwrapErr;
    use testresult::TestResult;

    use omnius_core_base::{
        clock::{Clock, ClockUtc},
        sleeper::{Sleeper, SleeperImpl},
        tsid::{TsidProvider, TsidProviderImpl},
    };

    use crate::{
        base::lifecycle::Shutdown as _,
        core::file::{
            publisher::FilePublisher,
            subscriber::subscribed_file_record::{SubscribedFileRecord, SubscribedFileRecordStatus},
        },
        prelude::*,
        test_support::TEST_WATCHDOG,
    };

    use super::FileSubscriber;

    const BLOCK_SIZE: u32 = 256;

    // Data corruption: a file that is split and joined again has to keep every byte. The test takes the place of the exchanger, so it
    // reads from the store which blocks are missing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_published_file_is_restored_byte_for_byte() -> TestResult {
        for (name, content, min_rank) in [
            // A block of 256 bytes holds only a few hashes, so a file of 64 KiB has several Merkle layers.
            ("several Merkle layers", (0..64 * 1024).map(|i| (i % 251) as u8).collect::<Vec<u8>>(), 2),
            ("duplicate blocks", vec![0u8; 16 * 1024], 0),
            ("empty", Vec::new(), 0),
        ] {
            let max_rank = round_trip(&content).await?;
            assert!(max_rank >= min_rank, "{name}: {max_rank}");
        }
        Ok(())
    }

    // Data corruption: subscribed files of one root hash share its blocks, and each output has to be whole. The store is read as above.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn duplicate_subscribed_files_round_trip() -> TestResult {
        let content: Vec<u8> = (0..16 * 1024).map(|i| (i % 251) as u8).collect();
        round_trip_with_subscribed_files(&content, true).await?;
        Ok(())
    }

    /// Publishes the content, restores it through the subscriber, and returns the highest rank seen on the way.
    async fn round_trip(content: &[u8]) -> TestResult<u32> {
        round_trip_with_subscribed_files(content, false).await
    }

    async fn round_trip_with_subscribed_files(content: &[u8], duplicate: bool) -> TestResult<u32> {
        let dir = tempfile::tempdir()?;
        let source_path = dir.path().join("source.bin");
        let output_path = dir.path().join("output.bin");
        tokio::fs::write(&source_path, content).await?;

        let clock: Arc<dyn Clock + Send + Sync> = Arc::new(ClockUtc);
        let sleeper: Arc<dyn Sleeper + Send + Sync> = Arc::new(SleeperImpl);
        let tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>> = Arc::new(Mutex::new(TsidProviderImpl::new(ClockUtc, ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng)), 8)));

        let publisher = FilePublisher::new(&create_dir(dir.path(), "publisher")?, tsid_provider.clone(), clock.clone(), sleeper.clone()).await?;
        let subscriber = FileSubscriber::new(&create_dir(dir.path(), "subscriber")?, tsid_provider, clock, sleeper).await?;

        publisher.import(source_path.to_str().unwrap(), "source.bin", BLOCK_SIZE, None, 0).await?;
        let root_hash = tokio::time::timeout(TEST_WATCHDOG, async {
            loop {
                if let Some(root_hash) = publisher.get_published_root_hashes().await?.pop() {
                    return Result::Ok(root_hash);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await??;

        let id = subscriber.subscribe(&root_hash, output_path.to_str().unwrap(), None, 0).await?;

        let second_output = dir.path().join("second.bin");
        let second_id = if duplicate {
            Some(subscriber.subscribe(&root_hash, second_output.to_str().unwrap(), None, 0).await?)
        } else {
            None
        };

        // Takes the place of FileExchanger: reads the blocks that the subscriber waits for from the publisher.
        let mut max_rank = 0;
        tokio::time::timeout(TEST_WATCHDOG, async {
            loop {
                let file = subscriber.store.find_file(&id).await?.unwrap();
                if file.rank != SubscribedFileRecord::UNKNOWN_ROOT_RANK {
                    max_rank = max_rank.max(file.rank);
                }
                match file.status {
                    SubscribedFileRecordStatus::Completed => return Result::Ok(()),
                    SubscribedFileRecordStatus::Downloading => {
                        for block in subscriber.store.blocks(&root_hash, file.rank).await? {
                            if block.downloaded {
                                continue;
                            }
                            let value = publisher.read_block(&root_hash, &block.block_hash).await?.unwrap();
                            subscriber.write_block(&root_hash, &block.block_hash, value).await?;
                        }
                    }
                    SubscribedFileRecordStatus::Decoding | SubscribedFileRecordStatus::Finalizing => {}
                    _ => return Err(Error::new(ErrorKind::UnexpectedError).with_message(format!("decode failed: {:?}", file.failed_reason))),
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await??;

        assert_eq!(tokio::fs::read(&output_path).await?, content);

        if let Some(second_id) = second_id {
            wait_completed(&subscriber, &second_id).await?;
            assert_eq!(tokio::fs::read(&second_output).await?, content);
            // All ranks are already cached: a later subscribed file needs no received blocks.
            let third_output = dir.path().join("third.bin");
            let third_id = subscriber.subscribe(&root_hash, third_output.to_str().unwrap(), None, 0).await?;
            wait_completed(&subscriber, &third_id).await?;
            assert_eq!(tokio::fs::read(&third_output).await?, content);
            subscriber.remove(&id).await?;
            subscriber.remove(&second_id).await?;
            subscriber.remove(&third_id).await?;
            assert_eq!(tokio::fs::read(&output_path).await?, content);
            assert_eq!(tokio::fs::read(&second_output).await?, content);
            assert_eq!(tokio::fs::read(&third_output).await?, content);
        }

        publisher.shutdown().await;
        subscriber.shutdown().await;

        Ok(max_rank)
    }

    async fn wait_completed(subscriber: &FileSubscriber, id: &str) -> Result<()> {
        tokio::time::timeout(TEST_WATCHDOG, async {
            loop {
                let file = subscriber.store.find_file(id).await?.unwrap();
                match file.status {
                    SubscribedFileRecordStatus::Completed => return Result::Ok(()),
                    SubscribedFileRecordStatus::Failed | SubscribedFileRecordStatus::Canceled => {
                        return Err(Error::new(ErrorKind::UnexpectedError).with_message(format!("decode failed: {:?}", file.failed_reason)));
                    }
                    _ => tokio::time::sleep(Duration::from_millis(5)).await,
                }
            }
        })
        .await
        .map_err(|error| Error::new(ErrorKind::UnexpectedError).with_message(error.to_string()))?
    }

    fn create_dir(base: &Path, name: &str) -> Result<std::path::PathBuf> {
        let path = base.join(name);
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }
}
