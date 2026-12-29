use std::cmp::Ordering;

use omnius_core_omnikit::generated::omni_hash::{OmniHash, OmniHashAlgorithmType};

use crate::{generated::axus::model::AssetKey, model::ProfileId};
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

    use omnius_core_omnikit::generated::omni_hash::{OmniHash, OmniHashAlgorithmType};
    use omnius_core_rocketpack::{RocketPackBytesEncoder, RocketPackEncoder as _, RocketPackStruct as _};

    use super::AssetKey;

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
            // Packing checks the limit, so the bytes that a peer could send are written by hand.
            let mut bytes = Vec::new();
            let mut encoder = RocketPackBytesEncoder::new(&mut bytes);
            encoder.write_map(2)?;
            encoder.write_u64(0)?;
            encoder.write_string(&typ)?;
            encoder.write_u64(1)?;
            encoder.write_struct(&hash)?;
            assert_eq!(AssetKey::import(&bytes).is_ok(), accepted, "{typ}");
        }
        Ok(())
    }

    #[test]
    fn order_is_consistent_with_equality() {
        let key = |typ: &str, hash_typ: OmniHashAlgorithmType, value: u8| AssetKey {
            typ: typ.into(),
            hash: OmniHash {
                typ: hash_typ,
                value: vec![value],
            },
        };
        // Each of the others differs from the first in one field.
        let values = [
            key("a", OmniHashAlgorithmType::Sha3_256, 0),
            key("b", OmniHashAlgorithmType::Sha3_256, 0),
            key("a", OmniHashAlgorithmType::Blake3_256, 0),
            key("a", OmniHashAlgorithmType::Sha3_256, 1),
        ];
        for a in &values {
            for b in &values {
                assert_eq!(a.cmp(b) == std::cmp::Ordering::Equal, a == b);
                assert_eq!(a.partial_cmp(b), Some(a.cmp(b)));
                assert_eq!(a.cmp(b), b.cmp(a).reverse());
            }
        }
    }
}
