use omnius_axus_engine::model::SubscribedFileStatus;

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
        let Some(current) = self.state.service().find_subscription(id).await? else {
            return Err(UsecaseError::NotFound("no such subscription".to_string()));
        };
        if matches!(
            current.status,
            SubscribedFileStatus::Downloading | SubscribedFileStatus::Decoding | SubscribedFileStatus::Finalizing
        ) {
            return Err(UsecaseError::Conflict("cancel the subscription first".to_string()));
        }
        if delete_output {
            match tokio::fs::remove_file(current.output_path()).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        self.state.service().remove_subscription(id).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::usecase::{create_subscription::CreateSubscription, test_support::TestState};

    use super::*;

    async fn canceled_subscription(test: &TestState, name: &str) -> omnius_axus_engine::model::SubscribedFile {
        let hash = omnius_core_omnikit::generated::omni_hash::OmniHash {
            typ: omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType::Sha3_256,
            value: vec![7; 32],
        }
        .to_string();
        let subscription = CreateSubscription::new(&test.state).run(&hash, name).await.unwrap();
        test.state.service().cancel_subscription(&subscription.id).await.unwrap();
        test.state.service().find_subscription(&subscription.id).await.unwrap().unwrap()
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
        let active = CreateSubscription::new(&test.state).run(&hash, "active.bin").await.unwrap();
        assert!(matches!(remove.run(&active.id, true).await, Err(UsecaseError::Conflict(_))));
        assert!(test.state.service().find_subscription(&active.id).await.unwrap().is_some());
        test.close().await;
    }

    #[tokio::test]
    async fn the_output_stays_unless_deletion_is_requested() {
        let test = TestState::open(vec![], 0).await;
        let remove = RemoveSubscription::new(&test.state);

        let kept = canceled_subscription(&test, "kept.bin").await;
        std::fs::write(kept.output_path(), b"kept").unwrap();
        remove.run(&kept.id, false).await.unwrap();
        assert!(test.state.service().find_subscription(&kept.id).await.unwrap().is_none());
        assert_eq!(std::fs::read(kept.output_path()).unwrap(), b"kept");

        let dropped = canceled_subscription(&test, "dropped.bin").await;
        std::fs::write(dropped.output_path(), b"dropped").unwrap();
        remove.run(&dropped.id, true).await.unwrap();
        assert!(test.state.service().find_subscription(&dropped.id).await.unwrap().is_none());
        assert!(!dropped.output_path().exists());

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
        std::fs::create_dir(blocked.output_path()).unwrap();
        assert!(matches!(remove.run(&blocked.id, true).await, Err(UsecaseError::Io(_))));
        assert!(test.state.service().find_subscription(&blocked.id).await.unwrap().is_some());
        test.close().await;
    }
}
