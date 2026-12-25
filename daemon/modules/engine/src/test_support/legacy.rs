// Frozen pre-migration codecs. Only compatibility tests may use these types.
// NodeProfile follows the wire format with a signature: it packs without verifying, so tests can craft invalid values.
#![allow(dead_code)]
mod asset_key;
mod file_ref;
mod merkle_layer;
mod node_profile;
pub mod session;
pub use asset_key::AssetKey;
pub use file_ref::FileRef;
pub use merkle_layer::MerkleLayer;
pub use node_profile::NodeProfile;

use std::fmt::Debug;

use omnius_core_rocketpack::{RocketPackBytesDecoder, RocketPackBytesEncoder};
use testresult::TestResult;

use crate::{model, prelude::*, protocol::MessageCodec};

/// Compares the codecs in use with the frozen ones.
pub(crate) struct Legacy;

impl Legacy {
    /// The frozen form of a profile.
    pub(crate) fn profile(value: &model::NodeProfile) -> NodeProfile {
        NodeProfile::new(value.public_key().to_vec(), value.addrs().to_vec(), value.updated_time(), value.signature().to_vec())
    }

    /// Both encode to the same bytes, and each reads what the other wrote.
    pub(crate) fn assert_same_type<L, W>(old: &L, new: &W) -> TestResult
    where
        L: RocketPackStruct + PartialEq + Debug,
        W: RocketPackStruct + PartialEq + Debug,
    {
        assert_eq!(old.export()?, new.export()?);
        assert_eq!(&L::import(&new.export()?)?, old);
        assert_eq!(&W::import(&old.export()?)?, new);
        Ok(())
    }

    /// The same as `assert_same_type`, for a value that crosses the wire through a codec.
    pub(crate) fn assert_same_message<C, L>(old: &L, new: &C::Message) -> TestResult
    where
        C: MessageCodec,
        C::Message: PartialEq + Debug,
        L: RocketPackStruct + PartialEq + Debug,
    {
        let old_bytes = old.export()?;
        let new_bytes = C::encode(new)?;
        assert_eq!(old_bytes, new_bytes);
        assert_eq!(&C::decode(&old_bytes)?, new);
        assert_eq!(&L::import(&new_bytes)?, old);
        Ok(())
    }

    /// Changes the fields of an encoded value (missing, null, reordered, duplicated, unknown, trailing bytes) and
    /// requires the decoder in use to accept exactly what the frozen one accepts.
    pub(crate) fn assert_same_acceptance<L: RocketPackStruct>(old: &L, accepts_new: impl Fn(&[u8]) -> bool) -> TestResult {
        let bytes = old.export()?;
        let mut decoder = RocketPackBytesDecoder::new(&bytes);
        let count = decoder.read_map()?;
        let mut fields = Vec::new();
        for _ in 0..count {
            let start = decoder.position();
            decoder.read_u64()?;
            let value_start = decoder.position();
            decoder.skip_field()?;
            fields.push((bytes[start..value_start].to_vec(), bytes[value_start..decoder.position()].to_vec()));
        }
        let mut variants = vec![vec![]];
        for index in 0..fields.len() {
            let mut missing = fields.clone();
            missing.remove(index);
            variants.push(missing);
            let mut null = fields.clone();
            null[index].1 = vec![0xf6];
            variants.push(null);
        }
        let mut reversed = fields.clone();
        reversed.reverse();
        variants.push(reversed);
        let mut duplicate = fields.clone();
        duplicate.extend(fields.clone());
        variants.push(duplicate);
        let mut unknown = fields;
        unknown.insert(0, (vec![0x18, 99], vec![0x81, 0xf6]));
        variants.push(unknown);
        for fields in variants {
            let mut bytes = Vec::new();
            RocketPackBytesEncoder::new(&mut bytes).write_map(fields.len())?;
            for (key, value) in fields {
                bytes.extend(key);
                bytes.extend(value);
            }
            for trailing in [false, true] {
                if trailing {
                    bytes.push(0xff);
                }
                assert_eq!(L::import(&bytes).is_ok(), accepts_new(&bytes), "acceptance differs for {}", hex::encode(&bytes));
            }
        }
        Ok(())
    }
}
