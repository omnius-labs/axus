pub mod auth;
pub mod engine;

use std::sync::Arc;

use tokio_util::bytes::Bytes;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::{
    core::{
        file::{publisher::FilePublisher, subscriber::FileSubscriber},
        node::node_finder::NodeFinder,
        profile::{exchanger::ProfileExchanger, store::ProfileStore},
    },
    generated::axus::file::MAX_BLOCK_LENGTH,
    model::{AppendContentResult, NodeProfile, Profile, ProfileDraft, ProfileId, PublishedFile, PublishedFileRemoveResult, SubscribedFile},
    prelude::*,
};

/// The operations that have no service of their own yet. [`Engine`](engine::Engine) starts and stops the components behind them.
pub struct AxusService {
    node_finder: Arc<NodeFinder>,
    file_publisher: Arc<FilePublisher>,
    file_subscriber: Arc<FileSubscriber>,
    profile_store: Arc<ProfileStore>,
    profile_exchanger: Arc<ProfileExchanger>,
}

impl AxusService {
    pub async fn create_published_file(&self, staging_dir: &std::path::Path, file_name: &str, size: i64) -> Result<PublishedFile> {
        let file = self.file_publisher.create_published_file(staging_dir, file_name, size, MAX_BLOCK_LENGTH, None, 0).await?;
        Ok(file.into())
    }

    pub async fn create_published_file_from_library(&self, file_path: &str, file_name: &str, size: i64, modified_at: i64) -> Result<PublishedFile> {
        let file = self.file_publisher.import_library(file_path, file_name, size, modified_at, MAX_BLOCK_LENGTH).await?;
        Ok(file.into())
    }

    pub async fn append_published_file_content(&self, id: &str, offset: i64, bytes: Bytes) -> Result<AppendContentResult> {
        self.file_publisher.append_content(id, offset, bytes).await
    }

    pub async fn get_published_file(&self, id: &str) -> Result<Option<PublishedFile>> {
        Ok(self.file_publisher.get_published_file(id).await?.map(PublishedFile::from))
    }

    pub async fn list_published_files(&self) -> Result<Vec<PublishedFile>> {
        Ok(self.file_publisher.list_published_files().await?.into_iter().map(PublishedFile::from).collect())
    }

    pub async fn cancel_published_file(&self, id: &str) -> Result<bool> {
        self.file_publisher.cancel_published_file(id).await
    }

    pub async fn remove_published_file(&self, id: &str) -> Result<PublishedFileRemoveResult> {
        self.file_publisher.remove_published_file(id).await
    }

    pub async fn create_subscribed_file(&self, root_hash: &OmniHash, output_path: &str) -> Result<String> {
        self.file_subscriber.subscribe(root_hash, output_path, None, 0).await
    }

    pub async fn get_subscribed_file(&self, id: &str) -> Result<Option<SubscribedFile>> {
        Ok(self.file_subscriber.find_file(id).await?.map(SubscribedFile::from))
    }

    pub async fn list_subscribed_files(&self) -> Result<Vec<SubscribedFile>> {
        Ok(self.file_subscriber.list_files().await?.into_iter().map(SubscribedFile::from).collect())
    }

    pub async fn cancel_subscribed_file(&self, id: &str) -> Result<()> {
        self.file_subscriber.cancel(id).await
    }

    pub async fn remove_subscribed_file(&self, id: &str) -> Result<()> {
        self.file_subscriber.remove(id).await
    }

    pub fn my_node_profile(&self) -> NodeProfile {
        self.node_finder.my_node_profile()
    }

    pub async fn create_profile(&self, name: &str) -> Result<Profile> {
        let profile = self.profile_store.create(name).await?;
        self.profile_exchanger.refresh_provided().await?;
        Ok(profile)
    }

    pub async fn list_profiles(&self) -> Result<Vec<Profile>> {
        self.profile_store.list().await
    }

    pub async fn get_profile(&self, id: &ProfileId) -> Result<Option<Profile>> {
        self.profile_store.get(id).await
    }

    pub async fn active_profile(&self) -> Result<Option<Profile>> {
        self.profile_store.active().await
    }

    pub async fn activate_profile(&self, id: &ProfileId) -> Result<()> {
        self.profile_store.activate(id).await
    }

    pub async fn update_profile(&self, id: &ProfileId, draft: ProfileDraft) -> Result<Profile> {
        self.profile_store.update(id, draft).await
    }

    pub async fn fetch_profile(&self, id: &ProfileId) -> Result<Profile> {
        self.profile_exchanger.fetch(id).await
    }

    pub async fn stored_profile(&self, id: &ProfileId) -> Result<Option<Profile>> {
        self.profile_exchanger.stored(id).await
    }
}
