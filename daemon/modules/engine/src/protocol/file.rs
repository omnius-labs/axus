use omnius_core_rocketpack::{RocketPackDecoderError, RocketPackEncoderError, RocketPackStruct as _};

use crate::generated::axus::file as wire;

use super::MessageCodec;

/// The largest frame a FileExchanger message may be: the largest block plus the hash and the tags a block message carries.
pub const MAX_FRAME_LENGTH: usize = wire::MAX_BLOCK_LENGTH as usize + 256;

/// The FileExchanger message is a generated type as it is, so the codec only fixes the wire it travels on.
pub(crate) struct ExchangeMessageCodec;

impl MessageCodec for ExchangeMessageCodec {
    type Message = wire::ExchangeMessage;
    type Wire = wire::ExchangeMessage;

    fn to_wire(value: &Self::Message) -> Self::Wire {
        value.clone()
    }

    fn from_wire(value: Self::Wire) -> std::result::Result<Self::Message, RocketPackDecoderError> {
        Ok(value)
    }

    /// Encodes without copying the block body into a wire value first.
    fn encode(value: &Self::Message) -> std::result::Result<Vec<u8>, RocketPackEncoderError> {
        value.export()
    }
}

#[cfg(test)]
mod tests {
    use testresult::TestResult;

    use omnius_core_omnikit::generated::omni_hash::{OmniHash, OmniHashAlgorithmType};
    use omnius_core_rocketpack::{RocketPackBytesEncoder, RocketPackDecoderError, RocketPackEncoder as _};

    use crate::{
        generated::axus::file::{ExchangeMessage, MAX_BLOCK_LENGTH, MAX_REQUEST_BLOCK_HASHES},
        protocol::MessageCodec as _,
    };

    use super::{ExchangeMessageCodec, MAX_FRAME_LENGTH};

    fn hash(value: u8) -> OmniHash {
        OmniHash {
            typ: OmniHashAlgorithmType::Sha3_256,
            value: vec![value; 64],
        }
    }

    // The transfers that send a Cancel also finish without it, so only this test shows a Cancel that cannot be read.
    #[test]
    fn a_cancel_round_trips() -> TestResult {
        let message = ExchangeMessage::Cancel {
            block_hashes: vec![hash(1), hash(2)],
        };
        assert_eq!(ExchangeMessageCodec::decode(&ExchangeMessageCodec::encode(&message)?)?, message);
        Ok(())
    }

    #[test]
    fn the_frame_limit_fits_the_largest_messages_and_rejects_longer_blocks() -> TestResult {
        let largest_block = ExchangeMessage::Block {
            block_hash: hash(1),
            value: vec![0; MAX_BLOCK_LENGTH as usize],
        };
        let largest_request = ExchangeMessage::Request {
            block_hashes: vec![hash(1); MAX_REQUEST_BLOCK_HASHES as usize],
        };
        assert!(ExchangeMessageCodec::encode(&largest_block)?.len() <= MAX_FRAME_LENGTH);
        assert!(ExchangeMessageCodec::encode(&largest_request)?.len() <= MAX_FRAME_LENGTH);
        assert!(
            ExchangeMessageCodec::encode(&ExchangeMessage::Block {
                block_hash: hash(1),
                value: vec![0; MAX_BLOCK_LENGTH as usize + 1],
            })
            .is_err()
        );

        Ok(())
    }

    #[test]
    fn a_hash_list_over_the_limit_is_rejected_at_decode() -> TestResult {
        for (variant, context) in [(6u64, "ExchangeMessage.Request.block_hashes"), (9, "ExchangeMessage.Cancel.block_hashes")] {
            let count = MAX_REQUEST_BLOCK_HASHES as usize + 1;
            let mut bytes = Vec::new();
            let mut encoder = RocketPackBytesEncoder::new(&mut bytes);
            encoder.write_map(1)?;
            encoder.write_u64(variant)?;
            encoder.write_map(1)?;
            encoder.write_u64(1)?;
            encoder.write_array(count)?;
            // The elements are nulls that cannot be decoded, so only the count can cause this error.
            bytes.resize(bytes.len() + count * 2, 0xf6);
            let error = ExchangeMessageCodec::decode(&bytes).unwrap_err();
            assert!(
                matches!(error, RocketPackDecoderError::LengthOutOfRange { context: actual, .. } if actual == context),
                "{context}: {error:?}"
            );
        }
        Ok(())
    }
}
