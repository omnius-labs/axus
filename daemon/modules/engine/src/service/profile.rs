use std::sync::Arc;

use crate::{
    core::profile::{exchanger::ProfileExchanger, store::ProfileStore},
    model::{Profile, ProfileDraft, ProfileId},
    prelude::*,
};

/// Keeps the Profiles of this node and fetches those of others.
pub struct ProfileService {
    pub(super) store: Arc<ProfileStore>,
    pub(super) exchanger: Arc<ProfileExchanger>,
}

impl ProfileService {
    pub async fn create_profile(&self, name: &str) -> Result<Profile> {
        let profile = self.store.create(name).await?;
        self.exchanger.refresh_provided().await?;
        Ok(profile)
    }

    pub async fn list_profiles(&self) -> Result<Vec<Profile>> {
        self.store.list().await
    }

    pub async fn get_profile(&self, id: &ProfileId) -> Result<Option<Profile>> {
        self.store.get(id).await
    }

    pub async fn active_profile(&self) -> Result<Option<Profile>> {
        self.store.active().await
    }

    pub async fn activate_profile(&self, id: &ProfileId) -> Result<()> {
        self.store.activate(id).await
    }

    /// Replaces every list of a Profile. Fails when the Profile is no longer at `base_version`.
    pub async fn update_profile(&self, id: &ProfileId, base_version: u64, draft: ProfileDraft) -> Result<Profile> {
        self.store.update(id, base_version, draft).await
    }

    pub async fn fetch_profile(&self, id: &ProfileId) -> Result<Profile> {
        self.exchanger.fetch(id).await
    }

    pub async fn stored_profile(&self, id: &ProfileId) -> Result<Option<Profile>> {
        self.exchanger.stored(id).await
    }
}
