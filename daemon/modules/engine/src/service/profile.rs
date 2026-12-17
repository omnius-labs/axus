use std::{path::Path, sync::Arc};

use chrono::Utc;
use omnius_core_base::clock::Clock;

mod key;
mod repo;
mod store;

#[cfg(test)]
pub(crate) use self::store::ProfileStore as TestProfileStore;
use self::store::ProfileStore;
use crate::{
    base::runtime::Shutdown,
    core::profile_exchanger::{ProfileExchanger, ProfileSnapshots},
    model::{Profile, ProfileDraft, ProfileId},
    prelude::*,
};

/// The Profile state, opened before the exchanger that serves it and closed after it.
///
/// It holds the owned Profiles with their keys and the fetched Profiles. The exchanger receives only [`Self::snapshots`],
/// which serves signed snapshots and stores verified ones in a record of their own, so a fetched snapshot can never replace
/// a local identity and the exchanger never reads a key or a draft.
pub(crate) struct ProfileState {
    store: Arc<ProfileStore>,
}

impl ProfileState {
    /// Opens the state directory, recovers keys and bodies, and ensures one active Profile.
    pub(crate) async fn open(profile_dir: &Path, clock: Arc<dyn Clock<Utc> + Send + Sync>) -> Result<Self> {
        Ok(Self {
            store: Arc::new(ProfileStore::open(profile_dir, clock).await?),
        })
    }

    /// The verified snapshot operations of the exchange worker.
    pub(crate) fn snapshots(&self) -> Arc<dyn ProfileSnapshots> {
        self.store.clone()
    }

    /// Closes the database so that the state directory can be opened again.
    pub(crate) fn closer(&self) -> Arc<dyn Shutdown + Send + Sync> {
        self.store.clone()
    }
}

/// The Profiles this node owns, and the signed Profiles it fetched from other nodes.
#[derive(Clone)]
pub struct ProfileService {
    profile_store: Arc<ProfileStore>,
    profile_exchanger: Arc<ProfileExchanger>,
}

impl ProfileService {
    pub(crate) fn new(state: ProfileState, profile_exchanger: Arc<ProfileExchanger>) -> Self {
        Self {
            profile_store: state.store,
            profile_exchanger,
        }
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
