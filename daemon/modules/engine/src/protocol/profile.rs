use super::MessageCodec;
use crate::{generated::axus::profile as wire, model::Profile, prelude::*};

/// The largest frame a ProfileExchanger message may be: the largest Profile plus the response envelope.
pub const MAX_FRAME_LENGTH: usize = Profile::MAX_ENCODED_LENGTH + 256;

/// The ProfileExchanger message is a generated type as it is, so the codec only fixes the wire it travels on.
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

    fn encode(value: &Self::Message) -> std::result::Result<Vec<u8>, RocketPackEncoderError> {
        value.export()
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use omnius_core_omnikit::generated::omni_sign::{OmniSignType, OmniSigner};
    use omnius_core_rocketpack::RocketPackBytesEncoder;
    use testresult::TestResult;

    use crate::{
        generated::axus::profile::{ExchangeMessage, MAX_PROFILE_ID_LENGTH},
        model::{Profile, ProfileDraft},
        prelude::*,
        protocol::MessageCodec as _,
    };

    use super::{ExchangeMessageCodec, MAX_FRAME_LENGTH};

    fn profile() -> Profile {
        let signer = OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "Anonymous").unwrap();
        Profile::sign(&signer, 1, Timestamp::from_second(100).unwrap(), ProfileDraft::default()).unwrap()
    }

    #[test]
    fn every_message_round_trips() -> TestResult {
        let profile = profile();
        let messages = [
            ExchangeMessage::Request {
                profile_id: profile.id().to_string(),
            },
            ExchangeMessage::Response { profile: profile.to_wire() },
            ExchangeMessage::NotFound {
                profile_id: profile.id().to_string(),
            },
        ];
        for message in messages {
            assert_eq!(ExchangeMessageCodec::decode(&ExchangeMessageCodec::encode(&message)?)?, message);
        }
        Ok(())
    }

    #[test]
    fn a_profile_id_over_the_limit_is_rejected_at_decode() -> TestResult {
        for (variant, context) in [(1u64, "ExchangeMessage.Request.profile_id"), (3, "ExchangeMessage.NotFound.profile_id")] {
            let mut bytes = Vec::new();
            let mut encoder = RocketPackBytesEncoder::new(&mut bytes);
            encoder.write_map(1)?;
            encoder.write_u64(variant)?;
            encoder.write_map(1)?;
            encoder.write_u64(1)?;
            encoder.write_string(&"a".repeat(MAX_PROFILE_ID_LENGTH as usize + 1))?;
            let error = ExchangeMessageCodec::decode(&bytes).unwrap_err();
            assert!(
                matches!(error, RocketPackDecoderError::LengthOutOfRange { context: actual, .. } if actual == context),
                "{context}: {error:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn the_frame_limit_fits_the_response_with_the_largest_profile() -> TestResult {
        let profile = profile();
        let envelope = ExchangeMessageCodec::encode(&ExchangeMessage::Response { profile: profile.to_wire() })?.len() - profile.export()?.len();

        assert!(Profile::MAX_ENCODED_LENGTH + envelope <= MAX_FRAME_LENGTH);
        Ok(())
    }
}
