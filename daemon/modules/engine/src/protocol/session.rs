use super::MessageCodec;
use crate::{core::session::message as domain, generated::axus::session as wire, prelude::*};
mod decoder;
use decoder::{ScalarDecoder, ScalarPolicy};

pub(crate) struct HelloMessageCodec;
impl MessageCodec for HelloMessageCodec {
    type Message = domain::HelloMessage;
    type Wire = wire::HelloMessage;
    fn to_wire(value: &Self::Message) -> Self::Wire {
        Self::Wire { version: value.version as u32 }
    }
    fn from_wire(value: Self::Wire) -> std::result::Result<Self::Message, RocketPackDecoderError> {
        Ok(Self::Message {
            version: domain::SessionVersion::from_repr(value.version).ok_or(RocketPackDecoderError::Other("invalid session version"))?,
        })
    }

    fn unpack(decoder: &mut impl RocketPackDecoder) -> std::result::Result<Self::Message, RocketPackDecoderError> {
        Self::from_wire(Self::Wire::unpack(&mut ScalarDecoder::new(decoder, ScalarPolicy::Version))?)
    }
}

pub(crate) struct V1RequestMessageCodec;
impl MessageCodec for V1RequestMessageCodec {
    type Message = domain::V1RequestMessage;
    type Wire = wire::V1RequestMessage;
    fn to_wire(value: &Self::Message) -> Self::Wire {
        Self::Wire {
            request_type: value.request_type as u32,
        }
    }
    fn from_wire(value: Self::Wire) -> std::result::Result<Self::Message, RocketPackDecoderError> {
        Ok(Self::Message {
            request_type: domain::V1RequestType::from_repr(value.request_type).ok_or(RocketPackDecoderError::Other("invalid request type"))?,
        })
    }

    fn unpack(decoder: &mut impl RocketPackDecoder) -> std::result::Result<Self::Message, RocketPackDecoderError> {
        Self::from_wire(Self::Wire::unpack(&mut ScalarDecoder::new(decoder, ScalarPolicy::Request))?)
    }
}

pub(crate) struct V1ResultMessageCodec;
impl MessageCodec for V1ResultMessageCodec {
    type Message = domain::V1ResultMessage;
    type Wire = wire::V1ResultMessage;
    fn to_wire(value: &Self::Message) -> Self::Wire {
        Self::Wire {
            result_type: value.result_type as u32,
        }
    }
    fn from_wire(value: Self::Wire) -> std::result::Result<Self::Message, RocketPackDecoderError> {
        Ok(Self::Message {
            result_type: domain::V1ResultType::from_repr(value.result_type).ok_or(RocketPackDecoderError::Other("invalid result type"))?,
        })
    }

    fn unpack(decoder: &mut impl RocketPackDecoder) -> std::result::Result<Self::Message, RocketPackDecoderError> {
        Self::from_wire(Self::Wire::unpack(&mut ScalarDecoder::new(decoder, ScalarPolicy::Result))?)
    }
}

#[cfg(test)]
mod tests {
    use testresult::TestResult;

    use super::{HelloMessageCodec, V1RequestMessageCodec, V1ResultMessageCodec};
    use crate::{
        core::session::message as domain,
        prelude::*,
        protocol::MessageCodec as _,
        test_support::legacy::{self, Legacy},
    };

    // Compatibility: a session starts only when nodes of both versions read these messages.
    #[test]
    fn session_messages_keep_their_bytes() -> TestResult {
        let hello = domain::HelloMessage {
            version: domain::SessionVersion::V1,
        };
        Legacy::assert_same_message::<HelloMessageCodec, _>(
            &legacy::session::HelloMessage {
                version: legacy::session::SessionVersion::V1,
            },
            &hello,
        )?;
        assert_eq!(HelloMessageCodec::encode(&hello)?, vec![0xa1, 0, 1]);

        for (old, new) in [
            (legacy::session::V1RequestType::Unknown, domain::V1RequestType::Unknown),
            (legacy::session::V1RequestType::NodeFinder, domain::V1RequestType::NodeFinder),
            (legacy::session::V1RequestType::FileExchanger, domain::V1RequestType::FileExchanger),
        ] {
            let value = domain::V1RequestMessage { request_type: new };
            Legacy::assert_same_message::<V1RequestMessageCodec, _>(&legacy::session::V1RequestMessage { request_type: old }, &value)?;
            assert_eq!(V1RequestMessageCodec::encode(&value)?, vec![0xa1, 0, new as u8]);
        }

        for (old, new) in [
            (legacy::session::V1ResultType::Unknown, domain::V1ResultType::Unknown),
            (legacy::session::V1ResultType::Accept, domain::V1ResultType::Accept),
            (legacy::session::V1ResultType::Reject, domain::V1ResultType::Reject),
        ] {
            let value = domain::V1ResultMessage { result_type: new };
            Legacy::assert_same_message::<V1ResultMessageCodec, _>(&legacy::session::V1ResultMessage { result_type: old }, &value)?;
            assert_eq!(V1ResultMessageCodec::encode(&value)?, vec![0xa1, 0, new as u8]);
        }
        Ok(())
    }

    // Compatibility: a node with the hand-written codecs and a node with these accept the same messages.
    #[test]
    fn session_decoders_accept_what_the_hand_written_codecs_accepted() -> TestResult {
        Legacy::assert_same_acceptance(
            &legacy::session::HelloMessage {
                version: legacy::session::SessionVersion::V1,
            },
            |b| HelloMessageCodec::decode(b).is_ok(),
        )?;
        Legacy::assert_same_acceptance(
            &legacy::session::V1RequestMessage {
                request_type: legacy::session::V1RequestType::Unknown,
            },
            |b| V1RequestMessageCodec::decode(b).is_ok(),
        )?;
        Legacy::assert_same_acceptance(
            &legacy::session::V1ResultMessage {
                result_type: legacy::session::V1ResultType::Unknown,
            },
            |b| V1ResultMessageCodec::decode(b).is_ok(),
        )?;

        // A duplicated field with an invalid value is rejected wherever the invalid value is.
        for values in [[9, 1], [1, 9], [9, 9], [1, 1]] {
            let bytes = vec![0xa2, 0, values[0], 0, values[1]];
            for (name, old, new) in [
                ("hello", legacy::session::HelloMessage::import(&bytes).is_ok(), HelloMessageCodec::decode(&bytes).is_ok()),
                (
                    "request",
                    legacy::session::V1RequestMessage::import(&bytes).is_ok(),
                    V1RequestMessageCodec::decode(&bytes).is_ok(),
                ),
                (
                    "result",
                    legacy::session::V1ResultMessage::import(&bytes).is_ok(),
                    V1ResultMessageCodec::decode(&bytes).is_ok(),
                ),
            ] {
                assert_eq!(old, new, "{name} {values:?}");
            }
        }
        Ok(())
    }
}
