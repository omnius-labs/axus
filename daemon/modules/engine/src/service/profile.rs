use std::sync::Arc;

use crate::{
    core::negotiator::{ProfileExchanger, ProfileStore},
    model::{Profile, ProfileDraft, ProfileId},
    prelude::*,
};

/// The Profiles this node owns, and the signed Profiles it fetched from other nodes.
#[derive(Clone)]
pub struct ProfileService {
    profile_store: Arc<ProfileStore>,
    profile_exchanger: Arc<ProfileExchanger>,
}

impl ProfileService {
    pub(crate) fn new(profile_store: Arc<ProfileStore>, profile_exchanger: Arc<ProfileExchanger>) -> Self {
        Self { profile_store, profile_exchanger }
    }

    pub async fn create(&self, name: &str) -> Result<Profile> {
        let profile = self.profile_store.create(name).await?;
        self.profile_exchanger.refresh_provided().await?;
        Ok(profile)
    }

    pub async fn list(&self) -> Result<Vec<Profile>> {
        self.profile_store.list().await
    }

    pub async fn get(&self, id: &ProfileId) -> Result<Option<Profile>> {
        self.profile_store.get(id).await
    }

    pub async fn active(&self) -> Result<Option<Profile>> {
        self.profile_store.active().await
    }

    pub async fn activate(&self, id: &ProfileId) -> Result<()> {
        self.profile_store.activate(id).await
    }

    pub async fn update(&self, id: &ProfileId, draft: ProfileDraft) -> Result<Profile> {
        self.profile_store.update(id, draft).await
    }

    /// Fetches the signed body of a Profile owned by another node and stores it.
    pub async fn fetch(&self, id: &ProfileId) -> Result<Profile> {
        self.profile_exchanger.fetch(id).await
    }

    /// The Profile of another node that was fetched earlier.
    pub async fn stored(&self, id: &ProfileId) -> Result<Option<Profile>> {
        self.profile_exchanger.stored(id).await
    }
}
