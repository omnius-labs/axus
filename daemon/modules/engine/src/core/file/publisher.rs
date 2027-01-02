use std::{path::Path, sync::Arc};

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio_util::bytes::Bytes;

use omnius_core_base::{clock::Clock, sleeper::Sleeper, tsid::TsidProvider};
use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::{
    base::lifecycle::Shutdown,
    model::{AppendContentResult, PublishedFileRemoveResult},
    prelude::*,
};

use self::{published_file_record::PublishedFileRecord, published_uncommitted_file_record::PublishedUncommittedFileRecord, store::FilePublisherStore, task_encoder::TaskEncoder};

mod published_committed_file_record;
mod published_file_record;
mod published_uncommitted_file_record;
mod repo;
mod store;
mod task_encoder;
mod util;

pub struct FilePublisher {
    store: Arc<FilePublisherStore>,
    task_encoder: Arc<TaskEncoder>,
}

#[async_trait]
impl Shutdown for FilePublisher {
    async fn shutdown(&self) {
        self.task_encoder.shutdown().await;
    }
}

#[allow(unused)]
impl FilePublisher {
    pub async fn new(
        state_dir: &Path,
        tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>,
        clock: Arc<dyn Clock + Send + Sync>,
        sleeper: Arc<dyn Sleeper + Send + Sync>,
    ) -> Result<Arc<Self>> {
        let store = FilePublisherStore::open(state_dir, tsid_provider, clock.clone()).await?;
        let task_encoder = TaskEncoder::new(store.clone(), clock, sleeper).await?;
        Ok(Arc::new(Self { store, task_encoder }))
    }
    pub async fn import(&self, file_path: &str, file_name: &str, block_size: u32, attrs: Option<&str>, priority: i64) -> Result<String> {
        let id = self.store.import(file_path, file_name, block_size, attrs, priority).await?;
        self.task_encoder.wake();
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_published_file(
        &self,
        staging_dir: &std::path::Path,
        file_name: &str,
        size: i64,
        block_size: u32,
        attrs: Option<&str>,
        priority: i64,
    ) -> Result<PublishedUncommittedFileRecord> {
        let file = self.store.create_published_file(staging_dir, file_name, size, block_size, attrs, priority).await?;
        self.task_encoder.wake();
        Ok(file)
    }

    pub async fn import_library(&self, file_path: &str, file_name: &str, size: i64, modified_at: i64, block_size: u32) -> Result<PublishedUncommittedFileRecord> {
        let file = self.store.import_library(file_path, file_name, size, modified_at, block_size).await?;
        self.task_encoder.wake();
        Ok(file)
    }

    pub async fn append_content(&self, id: &str, offset: i64, bytes: Bytes) -> Result<AppendContentResult> {
        let result = self.store.append_content(id, offset, bytes).await?;
        if matches!(result, AppendContentResult::Accepted { .. }) {
            self.task_encoder.wake();
        }
        Ok(result)
    }

    pub async fn get_published_file(&self, id: &str) -> Result<Option<PublishedFileRecord>> {
        self.store.get_published_file(id).await
    }

    pub async fn list_published_files(&self) -> Result<Vec<PublishedFileRecord>> {
        self.store.list_published_files().await
    }

    pub async fn cancel_published_file(&self, id: &str) -> Result<bool> {
        self.task_encoder.cancel(id);
        let changed = self.store.cancel_published_file(id).await?;
        Ok(changed)
    }

    pub async fn remove_published_file(&self, id: &str) -> Result<PublishedFileRemoveResult> {
        self.task_encoder.cancel(id);
        self.store.remove_published_file(id).await
    }
    pub async fn cancel(&self, id: &str) -> Result<()> {
        self.store.cancel(id).await?;
        self.task_encoder.cancel(id);
        self.store.cleanup_blocks(id).await
    }
    pub async fn remove(&self, root_hash: &OmniHash, file_name: &str) -> Result<()> {
        self.store.remove(root_hash, file_name).await
    }
    pub async fn read_block(&self, root_hash: &OmniHash, block_hash: &OmniHash) -> Result<Option<Bytes>> {
        self.store.read_block(root_hash, block_hash).await
    }
    pub async fn contains_blocks(&self, root_hash: &OmniHash, block_hashes: &[OmniHash]) -> Result<Vec<bool>> {
        self.store.contains_blocks(root_hash, block_hashes).await
    }
    pub async fn get_published_root_hashes(&self) -> Result<Vec<OmniHash>> {
        self.store.get_published_root_hashes().await
    }
}
