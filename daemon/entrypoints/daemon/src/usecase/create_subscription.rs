use std::str::FromStr as _;

use omnius_axus_engine::model::Subscription;
use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::{
    state::DaemonState,
    usecase::{error::UsecaseError, file_name::FileName},
};

/// Subscribes to a root hash and places the output under the configured download directory.
pub struct CreateSubscription<'a> {
    state: &'a DaemonState,
}

impl<'a> CreateSubscription<'a> {
    pub fn new(state: &'a DaemonState) -> Self {
        Self { state }
    }

    pub async fn run(&self, root_hash: &str, file_name: &str) -> Result<Subscription, UsecaseError> {
        FileName::validate(file_name)?;
        let root_hash = OmniHash::from_str(root_hash).map_err(|_| UsecaseError::Invalid("the root hash is invalid".to_string()))?;
        let output_path = self.state.conf.storage.download_dir.join(file_name);
        let output_path = output_path.to_str().ok_or_else(|| UsecaseError::Invalid("the file name is not valid UTF-8".to_string()))?;
        let id = self.state.engine().subscriptions().subscribe(&root_hash, output_path).await?;
        self.state
            .engine()
            .subscriptions()
            .find(&id)
            .await?
            .ok_or_else(|| UsecaseError::Internal("the subscription disappeared".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use omnius_axus_engine::model::SubscriptionStatus;

    use crate::usecase::test_support::TestState;

    use super::*;

    const ROOT_HASH: &str = "sha3-256:0707070707070707070707070707070707070707070707070707070707070707";

    #[tokio::test]
    async fn a_subscription_places_its_output_under_the_download_directory() {
        let test = TestState::open(vec![], 0).await;
        let hash = omnius_core_omnikit::generated::omni_hash::OmniHash {
            typ: omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType::Sha3_256,
            value: vec![7; 32],
        }
        .to_string();
        let subscription = CreateSubscription::new(&test.state).run(&hash, "out.bin").await.unwrap();
        assert!(subscription.status == SubscriptionStatus::Downloading);
        assert_eq!(subscription.output_path, test.state.conf.storage.download_dir.join("out.bin"));
        test.close().await;
    }

    #[tokio::test]
    async fn an_invalid_name_or_hash_creates_nothing() {
        let test = TestState::open(vec![], 0).await;
        let create = CreateSubscription::new(&test.state);
        assert!(matches!(create.run(ROOT_HASH, "../out.bin").await, Err(UsecaseError::Invalid(_))));
        assert!(matches!(create.run("not-a-hash", "out.bin").await, Err(UsecaseError::Invalid(_))));
        assert!(test.state.engine().subscriptions().list().await.unwrap().is_empty());
        test.close().await;
    }
}
