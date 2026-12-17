use super::store::PublicationView;
use super::{model::PublishedUncommittedFile, store::FilePublisherStore, task_encoder::TaskEncoder};
use crate::{
    base::runtime::Shutdown,
    core::file_exchanger::ProvidedBlocks,
    model::{AppendContentResult, PublicationRemoveResult},
    prelude::*,
};
use async_trait::async_trait;
use chrono::Utc;
use omnius_core_base::{clock::Clock, sleeper::Sleeper, tsid::TsidProvider};
use omnius_core_omnikit::generated::omni_hash::OmniHash;
use parking_lot::Mutex;
use std::{collections::HashSet, path::Path, sync::Arc};
use tokio_util::bytes::Bytes;

pub struct FilePublisher {
    pub(super) store: Arc<FilePublisherStore>,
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
        clock: Arc<dyn Clock<Utc> + Send + Sync>,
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
    pub async fn create_publication(
        &self,
        staging_dir: &std::path::Path,
        file_name: &str,
        size: i64,
        block_size: u32,
        attrs: Option<&str>,
        priority: i64,
    ) -> Result<PublishedUncommittedFile> {
        let file = self.store.create_publication(staging_dir, file_name, size, block_size, attrs, priority).await?;
        self.task_encoder.wake();
        Ok(file)
    }

    pub async fn import_library(&self, file_path: &str, file_name: &str, size: i64, modified_at: i64, block_size: u32) -> Result<PublishedUncommittedFile> {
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

    pub async fn get_publication(&self, id: &str) -> Result<Option<PublicationView>> {
        self.store.get_publication(id).await
    }

    pub async fn list_publications(&self) -> Result<Vec<PublicationView>> {
        self.store.list_publications().await
    }

    pub async fn cancel_publication(&self, id: &str) -> Result<bool> {
        self.task_encoder.cancel(id);
        let changed = self.store.cancel_publication(id).await?;
        Ok(changed)
    }

    pub async fn remove_publication(&self, id: &str) -> Result<PublicationRemoveResult> {
        self.task_encoder.cancel(id);
        self.store.remove_publication(id).await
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

#[async_trait]
impl ProvidedBlocks for FilePublisher {
    async fn provided_root_hashes(&self) -> Result<HashSet<OmniHash>> {
        Ok(self.store.get_published_root_hashes().await?.into_iter().collect())
    }

    async fn read_block(&self, root_hash: &OmniHash, block_hash: &OmniHash) -> Result<Option<Bytes>> {
        self.store.read_block(root_hash, block_hash).await
    }

    async fn contains_blocks(&self, root_hash: &OmniHash, block_hashes: &[OmniHash]) -> Result<Vec<bool>> {
        self.store.contains_blocks(root_hash, block_hashes).await
    }
}
