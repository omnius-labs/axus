use std::{collections::HashSet, sync::Arc};

use async_trait::async_trait;
use tokio_util::bytes::Bytes;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::prelude::*;

use super::WriteBlockResult;

/// The blocks this node can serve to other nodes.
///
/// The exchange workers read through this interface only. They do not know whether a block belongs to a publication
/// or to a subscription that already holds it, and they never open the repository behind it.
#[async_trait]
pub trait ProvidedBlocks: Send + Sync {
    /// The root hashes whose blocks this node serves.
    async fn provided_root_hashes(&self) -> Result<HashSet<OmniHash>>;

    /// A block of a provided root hash, or `None` when this node does not hold it.
    async fn read_block(&self, root_hash: &OmniHash, block_hash: &OmniHash) -> Result<Option<Bytes>>;

    /// Which of the blocks this node holds, in the order of `block_hashes`. One call answers a whole request.
    async fn contains_blocks(&self, root_hash: &OmniHash, block_hashes: &[OmniHash]) -> Result<Vec<bool>>;
}

/// The blocks this node wants from other nodes.
#[async_trait]
pub trait FetchedBlocks: Send + Sync {
    /// The root hashes this node fetches, in the order of their priority.
    async fn fetched_root_hashes(&self) -> Result<Vec<OmniHash>>;

    /// The blocks still missing for a root hash, with the rank each belongs to.
    async fn missing_blocks(&self, root_hash: &OmniHash) -> Result<Vec<(OmniHash, u32)>>;

    /// Accepts a received block. The implementation checks the content against `block_hash` and keeps nothing on a mismatch.
    async fn accept_block(&self, root_hash: &OmniHash, block_hash: &OmniHash, bytes: Bytes) -> Result<WriteBlockResult>;
}

/// Several sources of provided blocks seen as one. A block is provided when any source provides it.
pub struct ProvidedBlockSet {
    sources: Vec<Arc<dyn ProvidedBlocks>>,
}

impl ProvidedBlockSet {
    pub fn new(sources: Vec<Arc<dyn ProvidedBlocks>>) -> Self {
        Self { sources }
    }
}

#[async_trait]
impl ProvidedBlocks for ProvidedBlockSet {
    async fn provided_root_hashes(&self) -> Result<HashSet<OmniHash>> {
        let mut root_hashes = HashSet::new();
        for source in &self.sources {
            root_hashes.extend(source.provided_root_hashes().await?);
        }
        Ok(root_hashes)
    }

    async fn read_block(&self, root_hash: &OmniHash, block_hash: &OmniHash) -> Result<Option<Bytes>> {
        for source in &self.sources {
            if let Some(bytes) = source.read_block(root_hash, block_hash).await? {
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    }

    async fn contains_blocks(&self, root_hash: &OmniHash, block_hashes: &[OmniHash]) -> Result<Vec<bool>> {
        let mut found = vec![false; block_hashes.len()];
        for source in &self.sources {
            if found.iter().all(|found| *found) {
                break;
            }
            for (found, held) in found.iter_mut().zip(source.contains_blocks(root_hash, block_hashes).await?) {
                *found = *found || held;
            }
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use testresult::TestResult;

    use omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType;

    use super::*;

    /// Blocks held in memory, so a test needs no feature repository.
    pub(crate) struct MemoryBlocks {
        root_hash: OmniHash,
        blocks: HashMap<OmniHash, Bytes>,
    }

    impl MemoryBlocks {
        pub(crate) fn new(root_hash: OmniHash, blocks: Vec<(OmniHash, Bytes)>) -> Arc<Self> {
            Arc::new(Self {
                root_hash,
                blocks: blocks.into_iter().collect(),
            })
        }
    }

    #[async_trait]
    impl ProvidedBlocks for MemoryBlocks {
        async fn provided_root_hashes(&self) -> Result<HashSet<OmniHash>> {
            Ok(HashSet::from([self.root_hash.clone()]))
        }

        async fn read_block(&self, root_hash: &OmniHash, block_hash: &OmniHash) -> Result<Option<Bytes>> {
            Ok((root_hash == &self.root_hash).then(|| self.blocks.get(block_hash).cloned()).flatten())
        }

        async fn contains_blocks(&self, root_hash: &OmniHash, block_hashes: &[OmniHash]) -> Result<Vec<bool>> {
            Ok(block_hashes.iter().map(|hash| root_hash == &self.root_hash && self.blocks.contains_key(hash)).collect())
        }
    }

    fn hash(value: u8) -> OmniHash {
        OmniHash {
            typ: OmniHashAlgorithmType::Sha3_256,
            value: vec![value; 32],
        }
    }

    #[tokio::test]
    async fn a_set_provides_what_any_source_provides() -> TestResult {
        let first = MemoryBlocks::new(hash(1), vec![(hash(10), Bytes::from_static(b"a"))]);
        let second = MemoryBlocks::new(hash(2), vec![(hash(20), Bytes::from_static(b"b"))]);
        let set = ProvidedBlockSet::new(vec![first, second]);

        assert_eq!(set.provided_root_hashes().await?, HashSet::from([hash(1), hash(2)]));
        assert_eq!(set.read_block(&hash(2), &hash(20)).await?, Some(Bytes::from_static(b"b")));
        assert_eq!(set.read_block(&hash(2), &hash(10)).await?, None);
        assert_eq!(set.contains_blocks(&hash(1), &[hash(10), hash(20)]).await?, [true, false]);
        assert_eq!(set.contains_blocks(&hash(2), &[hash(10), hash(20)]).await?, [false, true]);
        Ok(())
    }
}
