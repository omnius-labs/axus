pub use crate::generated::axus::model::AssetKey;
use omnius_core_omnikit::generated::omni_hash::{OmniHash, OmniHashAlgorithmType};
use std::cmp::Ordering;

use crate::model::ProfileId;
impl Ord for AssetKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.typ
            .cmp(&other.typ)
            .then_with(|| Self::algorithm_order(&self.hash.typ).cmp(&Self::algorithm_order(&other.hash.typ)))
            .then_with(|| self.hash.value.cmp(&other.hash.value))
    }
}
impl PartialOrd for AssetKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl AssetKey {
    /// The type of the AssetKey that stands for a published file, whose hash is the root hash.
    const FILE_TYPE: &str = "file";
    /// The type of the AssetKey that stands for a Profile, whose hash is SHA3-256 of the Profile ID.
    const PROFILE_TYPE: &str = "profile";

    pub fn file(root_hash: OmniHash) -> Self {
        Self {
            typ: Self::FILE_TYPE.to_string(),
            hash: root_hash,
        }
    }

    pub fn profile(id: &ProfileId) -> Self {
        Self {
            typ: Self::PROFILE_TYPE.to_string(),
            hash: OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, id.as_str().as_bytes()),
        }
    }

    fn algorithm_order(value: &OmniHashAlgorithmType) -> u8 {
        match value {
            OmniHashAlgorithmType::None => 0,
            OmniHashAlgorithmType::Sha3_256 => 1,
            OmniHashAlgorithmType::Blake3_256 => 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use testresult::TestResult;

    use super::AssetKey;
    use crate::{model::ProfileId, prelude::*, test_support::legacy};
    use omnius_core_omnikit::generated::omni_hash::{OmniHash, OmniHashAlgorithmType};

    // Compatibility: nodes look a profile up by this key.
    #[test]
    fn a_profile_key_hashes_the_profile_id_with_sha3_256() -> TestResult {
        let id = ProfileId::new("Anonymous", b"known-public-key")?;
        let key = AssetKey::profile(&id);

        assert_eq!(key.typ, "profile");
        assert_eq!(key.hash, OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, id.as_str().as_bytes()));
        assert_ne!(key.typ, AssetKey::file(key.hash.clone()).typ);
        Ok(())
    }

    #[test]
    fn a_type_over_the_byte_limit_is_rejected() -> TestResult {
        // The limit counts bytes, so multi-byte characters reach it sooner.
        for typ in ["a".repeat(64), "a".repeat(65), format!("{}a", "日".repeat(21)), "日".repeat(22)] {
            let accepted = typ.len() <= 64;
            let hash = OmniHash {
                typ: OmniHashAlgorithmType::None,
                value: vec![],
            };
            let key = AssetKey {
                typ: typ.clone(),
                hash: hash.clone(),
            };
            assert_eq!(key.export().is_ok(), accepted, "{typ}");
            let old = legacy::AssetKey { typ: typ.clone(), hash }.export()?;
            assert_eq!(AssetKey::import(&old).is_ok(), accepted, "{typ}");
        }
        Ok(())
    }

    #[test]
    fn order_is_consistent_with_equality() {
        let values: Vec<_> = [OmniHashAlgorithmType::None, OmniHashAlgorithmType::Sha3_256, OmniHashAlgorithmType::Blake3_256]
            .into_iter()
            .flat_map(|typ| {
                ["", "a", "b"].into_iter().flat_map(move |text| {
                    let typ = typ.clone();
                    [vec![], vec![0], vec![1]].into_iter().map(move |value| AssetKey {
                        typ: text.into(),
                        hash: OmniHash { typ: typ.clone(), value },
                    })
                })
            })
            .collect();
        for a in &values {
            for b in &values {
                assert_eq!(a.cmp(b) == std::cmp::Ordering::Equal, a == b);
                assert_eq!(a.partial_cmp(b), Some(a.cmp(b)));
                assert_eq!(a.cmp(b), b.cmp(a).reverse());
            }
        }
    }
}
