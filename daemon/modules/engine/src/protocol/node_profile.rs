use omnius_core_omnikit::model::omni_addr::OmniAddr;

use crate::{generated::axus::model as wire, model::NodeProfile, prelude::*};

use super::{MessageCodec, uri::UriConverter};

pub(crate) struct NodeProfileCodec;

impl MessageCodec for NodeProfileCodec {
    type Message = NodeProfile;
    type Wire = wire::NodeProfile;

    fn to_wire(value: &NodeProfile) -> Self::Wire {
        Self::Wire {
            public_key: value.public_key().to_vec(),
            addrs: value.addrs().iter().map(|addr| addr.as_str().to_owned()).collect(),
            updated_time: value.updated_time(),
            signature: value.signature().to_vec(),
        }
    }

    fn from_wire(value: Self::Wire) -> std::result::Result<NodeProfile, RocketPackDecoderError> {
        NodeProfile::verified(value.public_key, value.addrs.into_iter().map(OmniAddr::from).collect(), value.updated_time, value.signature)
            .map_err(|_| RocketPackDecoderError::Other("invalid node profile signature"))
    }
}

impl NodeProfile {
    pub const MAX_WIRE_ADDRS: usize = wire::MAX_WIRE_ADDRS as usize;

    pub fn to_uri(&self) -> Result<String> {
        UriConverter::encode("node", &NodeProfileCodec::to_wire(self))
    }
}

impl std::str::FromStr for NodeProfile {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        Ok(NodeProfileCodec::from_wire(UriConverter::decode::<wire::NodeProfile>("node", text)?)?)
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use omnius_core_omnikit::model::omni_addr::OmniAddr;
    use testresult::TestResult;

    use super::NodeProfileCodec;
    use crate::{
        model::NodeProfile,
        protocol::MessageCodec as _,
        test_support::{TestNodeProfile, legacy::Legacy},
    };

    // NodeProfile signed by TestNodeProfile::signer() at FIXED_UPDATED_TIME. OpenSSL's Ed25519 produces the same signature
    // for the signing message.
    const PROFILE_HEX: &str = "a400582c302a300506032b6570032100ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c018261616162021a6553f1000358405349e0b3f1f6acbb37e3804cce16f1aee9c6f35f2655273a5d0078005da1d421593ec4e952baaa974b65fc7e34cf56cd2d629cf41007f5d8ed1aeb9b75afbd02";

    // Compatibility: profiles are exchanged and stored as these bytes, and the signature covers the signing message.
    #[test]
    fn a_node_profile_keeps_its_bytes() -> TestResult {
        let value = NodeProfile::sign(
            &TestNodeProfile::signer(),
            vec![OmniAddr::new("a"), OmniAddr::new("b")],
            Timestamp::from_second(TestNodeProfile::FIXED_UPDATED_TIME)?,
        )?;

        assert_eq!(hex::encode(NodeProfileCodec::encode(&value)?), PROFILE_HEX);
        Legacy::assert_same_message::<NodeProfileCodec, _>(&Legacy::profile(&value), &value)
    }
}
