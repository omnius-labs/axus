use jiff::Timestamp;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

pub struct PublishedCommittedFileRecord {
    pub id: String,
    pub root_hash: OmniHash,
    pub file_name: String,
    pub size: i64,
    pub block_size: u32,
    pub attrs: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone)]
pub struct PublishedCommittedBlockRecord {
    pub root_hash: OmniHash,
    pub block_hash: OmniHash,
    pub rank: u32,
    pub index: u32,
}
