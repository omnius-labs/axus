use jiff::Timestamp;

use crate::model::Profile;

/// A signed Profile received from another node and the time it was fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FetchedProfile {
    pub profile: Profile,
    pub fetched_time: Timestamp,
}

/// The result of storing a fetched snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FetchedProfileReplaceResult {
    /// The fetched snapshot replaced the stored one.
    Replaced,
    /// The same snapshot was fetched again and its fetch time was updated.
    Unchanged,
    /// The fetched snapshot is older than the stored one and was not stored.
    Stale,
    /// The fetched snapshot has the same update time and version but another body.
    Equivocation,
}
