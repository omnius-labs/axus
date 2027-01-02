pub mod auth;
pub mod engine;
pub mod file;
pub mod library;

use std::sync::Arc;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::{
    core::{
        file::subscriber::FileSubscriber,
        node::node_finder::NodeFinder,
        profile::{exchanger::ProfileExchanger, store::ProfileStore},
    },
    model::{NodeProfile, Profile, ProfileDraft, ProfileId, SubscribedFile},
    prelude::*,
};

/// The operations that have no service of their own yet. [`Engine`](engine::Engine) starts and stops the components behind them.
pub struct AxusService {
    node_finder: Arc<NodeFinder>,
    file_subscriber: Arc<FileSubscriber>,
    profile_store: Arc<ProfileStore>,
    profile_exchanger: Arc<ProfileExchanger>,
}

impl AxusService {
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
