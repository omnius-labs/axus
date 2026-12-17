use chrono::{DateTime, Utc};

use omnius_core_omnikit::generated::omni_hash::OmniHash;

/// One import as the API exposes it, from the declaration of its size to the committed file.
#[derive(Clone, Debug)]
pub struct Publication {
    pub id: String,
    pub file_name: String,
    pub size: i64,
    pub received_bytes: i64,
    pub status: PublicationStatus,
    pub root_hash: Option<OmniHash>,
    pub failed_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicationStatus {
    Receiving,
    Pending,
    Processing,
    Committed,
    Failed,
    Canceled,
}

/// What the publication did with a chunk of uploaded content.
#[derive(Debug, PartialEq, Eq)]
pub enum AppendContentResult {
    Accepted { received_bytes: i64 },
    OffsetMismatch { received_bytes: i64 },
    TooLarge { size: i64 },
    NotReceiving,
}

/// What removing a publication did.
#[derive(Debug, PartialEq, Eq)]
pub enum PublicationRemoveResult {
    Removed,
    Active,
    NotFound,
}
