use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::{
    model::{Profile, ProfileId},
    prelude::*,
};

/// The result of storing a fetched snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchedProfileReplaceResult {
    /// The fetched snapshot replaced the stored one.
    Replaced,
    /// The same snapshot was fetched again and its fetch time was updated.
    Unchanged,
    /// The fetched snapshot is older than the stored one and was not stored.
    Stale,
    /// The fetched snapshot has the same update time and version but another body.
    Equivocation,
}

/// The signed Profile snapshots the exchange worker serves and stores.
///
/// The worker reads the Profiles this node owns, and stores snapshots it fetched from other nodes. A fetched snapshot
/// goes to its own record, so it can never replace an owned Profile or its key, and the worker never sees a key or a draft.
#[async_trait]
pub trait ProfileSnapshots: Send + Sync {
    /// Every Profile this node owns, so that the worker advertises their IDs.
    async fn owned_profiles(&self) -> Result<Vec<Profile>>;

    /// The signed snapshot of an owned Profile.
    async fn owned_profile(&self, id: &ProfileId) -> Result<Option<Profile>>;

    /// The snapshot of another node's Profile that was fetched earlier.
    async fn fetched_profile(&self, id: &ProfileId) -> Result<Option<Profile>>;

    /// Stores a verified snapshot fetched from another node when it is the same as or newer than the stored one.
    async fn store_fetched_profile(&self, profile: &Profile, fetched_time: DateTime<Utc>) -> Result<FetchedProfileReplaceResult>;
}
