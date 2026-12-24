mod encoded_size;
pub(crate) mod file;
pub(crate) mod node;
mod node_profile;
pub(crate) mod profile;
pub(crate) mod session;
pub(crate) mod uri;

pub(crate) use encoded_size::EncodedSize;
pub(crate) use node_profile::NodeProfileCodec;

use omnius_core_rocketpack::RocketPackBytesDecoder;

use crate::prelude::*;

/// Domain values cross the wire only through an explicit codec.
pub(crate) trait MessageCodec {
    type Message;
    type Wire: RocketPackStruct;

    fn to_wire(value: &Self::Message) -> Self::Wire;
    fn from_wire(value: Self::Wire) -> std::result::Result<Self::Message, RocketPackDecoderError>;

    fn unpack(decoder: &mut impl RocketPackDecoder) -> std::result::Result<Self::Message, RocketPackDecoderError> {
        Self::from_wire(Self::Wire::unpack(decoder)?)
    }

    fn encode(value: &Self::Message) -> std::result::Result<Vec<u8>, RocketPackEncoderError> {
        Self::to_wire(value).export()
    }

    fn decode(bytes: &[u8]) -> std::result::Result<Self::Message, RocketPackDecoderError> {
        Self::unpack(&mut RocketPackBytesDecoder::new(bytes))
    }
}

#[cfg(test)]
mod tests {
    use omnius_core_omnikit::generated::omni_hash::{OmniHash, OmniHashAlgorithmType};
    use testresult::TestResult;

    use crate::{
        generated::axus,
        model::AssetKey,
        prelude::*,
        test_support::legacy::{self, Legacy},
    };

    fn hash(typ: OmniHashAlgorithmType, length: usize) -> OmniHash {
        OmniHash { typ, value: vec![3; length] }
    }

    // Compatibility: stored and exchanged values are read by nodes that have the hand-written codecs.
    #[test]
    fn generated_types_accept_what_the_hand_written_codecs_accepted() -> TestResult {
        let hash = hash(OmniHashAlgorithmType::None, 0);
        Legacy::assert_same_acceptance(
            &legacy::AssetKey {
                typ: "t".into(),
                hash: hash.clone(),
            },
            |b| AssetKey::import(b).is_ok(),
        )?;
        Legacy::assert_same_acceptance(
            &legacy::FileRef {
                name: "f".into(),
                hash: hash.clone(),
            },
            |b| axus::model::FileRef::import(b).is_ok(),
        )?;
        Legacy::assert_same_acceptance(&legacy::MerkleLayer { rank: 0, hashes: vec![hash] }, |b| axus::file::MerkleLayer::import(b).is_ok())
    }

    // Compatibility: the bytes of these types are hashed and stored, so they must not change.
    #[test]
    fn generated_types_keep_the_bytes_of_the_hand_written_codecs() -> TestResult {
        let empty = hash(OmniHashAlgorithmType::None, 0);
        let asset_key = AssetKey {
            typ: "t".into(),
            hash: empty.clone(),
        };
        assert_eq!(hex::encode(asset_key.export()?), "a200617401a201a101a00240");
        Legacy::assert_same_type(
            &legacy::AssetKey {
                typ: "t".into(),
                hash: empty.clone(),
            },
            &asset_key,
        )?;

        let file_ref = axus::model::FileRef {
            name: "f".into(),
            hash: empty.clone(),
        };
        assert_eq!(hex::encode(file_ref.export()?), "a200616601a201a101a00240");
        Legacy::assert_same_type(
            &legacy::FileRef {
                name: "f".into(),
                hash: empty.clone(),
            },
            &file_ref,
        )?;

        let layer = axus::file::MerkleLayer {
            rank: 3,
            hashes: vec![empty.clone()],
        };
        assert_eq!(hex::encode(layer.export()?), "a200030181a201a101a00240");
        Legacy::assert_same_type(&legacy::MerkleLayer { rank: 3, hashes: vec![empty] }, &layer)?;

        // The largest values of the fields, with each hash algorithm.
        for typ in [OmniHashAlgorithmType::None, OmniHashAlgorithmType::Sha3_256, OmniHashAlgorithmType::Blake3_256] {
            let largest = hash(typ.clone(), 64);
            for text in [String::new(), format!("{}a", "日".repeat(21))] {
                Legacy::assert_same_type(
                    &legacy::AssetKey {
                        typ: text.clone(),
                        hash: largest.clone(),
                    },
                    &AssetKey { typ: text, hash: largest.clone() },
                )?;
            }
            let hashes = vec![hash(typ, 64); 16];
            Legacy::assert_same_type(
                &legacy::MerkleLayer {
                    rank: u32::MAX,
                    hashes: hashes.clone(),
                },
                &axus::file::MerkleLayer { rank: u32::MAX, hashes },
            )?;
        }
        Ok(())
    }
}
