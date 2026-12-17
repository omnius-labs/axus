use omnius_axus_engine::model::SubscriptionStatus;

use crate::{state::DaemonState, usecase::error::UsecaseError};

/// Removes a settled subscription and, when asked, the output file it produced.
pub struct RemoveSubscription<'a> {
    state: &'a DaemonState,
}

impl<'a> RemoveSubscription<'a> {
    pub fn new(state: &'a DaemonState) -> Self {
        Self { state }
    }

    pub async fn run(&self, id: &str, delete_output: bool) -> Result<(), UsecaseError> {
        let Some(current) = self.state.engine().subscriptions().find(id).await? else {
            return Err(UsecaseError::NotFound("no such subscription".to_string()));
        };
        if matches!(
            current.status,
            SubscriptionStatus::Downloading | SubscriptionStatus::Decoding | SubscriptionStatus::Finalizing
        ) {
            return Err(UsecaseError::Conflict("cancel the subscription first".to_string()));
        }
        if delete_output {
            match tokio::fs::remove_file(current.output_path).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        self.state.engine().subscriptions().remove(id).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::usecase::test_support::TestState;

    use super::*;

    async fn canceled_subscription(test: &TestState, name: &str) -> omnius_axus_engine::model::Subscription {
        let hash = omnius_core_omnikit::generated::omni_hash::OmniHash {
            typ: omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType::Sha3_256,
            value: vec![7; 32],
        }
        .to_string();
        let hash = hash.parse().unwrap();
        let subscription = test.state.engine().subscriptions().subscribe(&hash, name).await.unwrap();
        test.state.engine().subscriptions().cancel(&subscription.id).await.unwrap();
        test.state.engine().subscriptions().find(&subscription.id).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn an_unknown_or_active_subscription_is_not_removed() {
        let test = TestState::open(vec![], 0).await;
        let remove = RemoveSubscription::new(&test.state);
        assert!(matches!(remove.run("missing", false).await, Err(UsecaseError::NotFound(_))));

        let hash = omnius_core_omnikit::generated::omni_hash::OmniHash {
            typ: omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType::Sha3_256,
            value: vec![7; 32],
        }
        .to_string();
        let hash = hash.parse().unwrap();
        let active = test.state.engine().subscriptions().subscribe(&hash, "active.bin").await.unwrap();
        assert!(matches!(remove.run(&active.id, true).await, Err(UsecaseError::Conflict(_))));
        assert!(test.state.engine().subscriptions().find(&active.id).await.unwrap().is_some());
        test.close().await;
    }

    #[tokio::test]
    async fn the_output_stays_unless_deletion_is_requested() {
        let test = TestState::open(vec![], 0).await;
        let remove = RemoveSubscription::new(&test.state);

        let kept = canceled_subscription(&test, "kept.bin").await;
        std::fs::write(&kept.output_path, b"kept").unwrap();
        remove.run(&kept.id, false).await.unwrap();
        assert!(test.state.engine().subscriptions().find(&kept.id).await.unwrap().is_none());
        assert_eq!(std::fs::read(&kept.output_path).unwrap(), b"kept");

        let dropped = canceled_subscription(&test, "dropped.bin").await;
        std::fs::write(&dropped.output_path, b"dropped").unwrap();
        remove.run(&dropped.id, true).await.unwrap();
        assert!(test.state.engine().subscriptions().find(&dropped.id).await.unwrap().is_none());
        assert!(!dropped.output_path.exists());

        let absent = canceled_subscription(&test, "absent.bin").await;
        remove.run(&absent.id, true).await.unwrap();
        test.close().await;
    }

    #[tokio::test]
    async fn an_output_that_cannot_be_deleted_keeps_the_subscription() {
        let test = TestState::open(vec![], 0).await;
        let remove = RemoveSubscription::new(&test.state);
        let blocked = canceled_subscription(&test, "blocked.bin").await;
        // A directory at the output path makes the file removal fail with something other than a missing file.
        std::fs::create_dir(&blocked.output_path).unwrap();
        assert!(matches!(remove.run(&blocked.id, true).await, Err(UsecaseError::Io(_))));
        assert!(test.state.engine().subscriptions().find(&blocked.id).await.unwrap().is_some());
        test.close().await;
    }
}
