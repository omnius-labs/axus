use std::time::SystemTime;

use jiff::Timestamp;
use tokio::fs::File;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

/// The work that fetches a root hash and places its output, as the API exposes it.
#[derive(Clone)]
pub struct SubscribedFile {
    pub id: String,
    pub root_hash: OmniHash,
    pub output_name: String,
    /// `None` until the root block is decoded.
    pub rank: Option<u32>,
    pub block_count_downloaded: u32,
    pub block_count_total: u32,
    pub status: SubscribedFileStatus,
    pub failed_reason: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscribedFileStatus {
    Downloading,
    Decoding,
    Finalizing,
    Completed,
    Failed,
    Canceled,
}

pub enum SubscribedFileCancelResult {
    /// The state after the request. A subscribed file that had already ended is unchanged.
    Canceled(SubscribedFile),
    Finalizing,
    NotFound,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SubscribedFileRemoveResult {
    Removed,
    Active,
    NotFound,
}

/// The output of a completed subscribed file, opened for reading.
pub struct SubscribedFileContent {
    pub file: File,
    pub file_name: String,
    pub size: u64,
    /// `None` where the file system does not record it.
    pub modified_at: Option<SystemTime>,
}

pub enum SubscribedFileOpenResult {
    Opened(SubscribedFileContent),
    NotCompleted,
    NotFound,
}
