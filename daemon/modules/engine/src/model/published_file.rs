use jiff::Timestamp;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

/// One import as the API exposes it, from the declaration of its size to the committed file.
#[derive(Clone)]
pub struct PublishedFile {
    pub id: String,
    pub file_name: String,
    pub size: i64,
    pub received_bytes: i64,
    pub status: PublishedFileStatus,
    pub root_hash: Option<OmniHash>,
    pub failed_reason: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishedFileStatus {
    Receiving,
    Pending,
    Processing,
    Committed,
    Failed,
    Canceled,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AppendContentResult {
    Accepted { received_bytes: i64 },
    OffsetMismatch { received_bytes: i64 },
    TooLarge { size: i64 },
    NotReceiving,
}

pub enum PublishedFileCancelResult {
    /// The state after the request. A published file that had already failed or been canceled is unchanged.
    Canceled(PublishedFile),
    Committed,
    NotFound,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PublishedFileRemoveResult {
    Removed,
    Active,
    NotFound,
}
