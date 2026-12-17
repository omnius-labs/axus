use std::time::SystemTime;

use chrono::{DateTime, Utc};

use omnius_core_omnikit::generated::omni_hash::OmniHash;

/// One download as the API exposes it, from the request for a root hash to the output file.
#[derive(Clone, Debug)]
pub struct Subscription {
    pub id: String,
    pub root_hash: OmniHash,
    pub output_name: String,
    /// `None` until the root block is decoded and the depth of the tree is known.
    pub rank: Option<u32>,
    pub block_count_downloaded: u32,
    pub block_count_total: u32,
    pub status: SubscriptionStatus,
    pub failed_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// The finished output of a completed download, opened for reading.
#[derive(Debug)]
pub struct SubscriptionOutput {
    pub name: String,
    pub size: u64,
    pub modified: SystemTime,
    pub file: tokio::fs::File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscriptionStatus {
    Downloading,
    Decoding,
    Finalizing,
    Completed,
    Failed,
    Canceled,
}

impl SubscriptionStatus {
    /// Whether the subscription still moves on its own and must be canceled before removal.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Downloading | Self::Decoding | Self::Finalizing)
    }
}
