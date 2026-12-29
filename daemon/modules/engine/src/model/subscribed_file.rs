use std::path::PathBuf;

use jiff::Timestamp;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

/// The work that fetches a root hash and places its output, as the API exposes it.
#[derive(Clone)]
pub struct SubscribedFile {
    pub id: String,
    pub root_hash: OmniHash,
    pub output_path: PathBuf,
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
