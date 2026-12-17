use std::path::{Path, PathBuf};

use testresult::TestResult;

use crate::{
    engine::{Engine, EngineOption},
    model::SubscriptionStatus,
};

use super::*;

/// Helpers shared by the subscription service tests.
struct Harness {
    engine: Engine,
}

impl Harness {
    async fn start(base: &Path, download_dir: Option<PathBuf>) -> Result<Self> {
        let option = EngineOption {
            download_dir,
            ..Default::default()
        };
        Ok(Self {
            engine: Engine::start(base.join("node"), "127.0.0.1:0", option).await?,
        })
    }

    fn subscriptions(&self) -> &SubscriptionService {
        self.engine.subscriptions()
    }

    fn output_of(base: &Path, name: &str) -> PathBuf {
        base.join("node/downloads").join(name)
    }

    fn hash() -> OmniHash {
        OmniHash {
            typ: omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType::Sha3_256,
            value: vec![7; 32],
        }
    }
}

#[tokio::test]
async fn the_output_goes_under_the_default_download_directory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), None).await?;

    let subscription = harness.subscriptions().subscribe(&Harness::hash(), "out.bin").await?;
    assert!(subscription.status == SubscriptionStatus::Downloading);
    assert_eq!(subscription.output_name, "out.bin");
    assert!(dir.path().join("node/downloads").is_dir(), "the engine creates the default directory");
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn the_output_goes_under_the_configured_download_directory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let configured = dir.path().join("elsewhere");
    let harness = Harness::start(dir.path(), Some(configured.clone())).await?;

    let subscription = harness.subscriptions().subscribe(&Harness::hash(), "out.bin").await?;
    assert_eq!(subscription.output_name, "out.bin");
    assert!(configured.is_dir(), "the engine creates the directory");
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_name_that_names_another_location_reserves_nothing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), None).await?;
    let outside = dir.path().join("outside.bin").to_string_lossy().to_string();

    for name in ["", ".", "..", "../outside.bin", "sub/out.bin", "/tmp/out.bin", outside.as_str(), "a\\b", "c:out.bin"] {
        let error = harness.subscriptions().subscribe(&Harness::hash(), name).await.unwrap_err();
        assert_eq!(error.kind(), &ErrorKind::InvalidFormat, "{name:?}");
    }
    assert!(harness.subscriptions().list().await?.is_empty());
    assert!(!dir.path().join("outside.bin").exists());
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_name_of_255_bytes_passes_the_check_and_256_fails() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), None).await?;

    assert!(harness.subscriptions().subscribe(&Harness::hash(), &"a".repeat(255)).await.is_ok());
    let error = harness.subscriptions().subscribe(&Harness::hash(), &"b".repeat(256)).await.unwrap_err();
    assert_eq!(error.kind(), &ErrorKind::InvalidFormat);
    assert_eq!(harness.subscriptions().list().await?.len(), 1);
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn an_unknown_subscription_is_not_found_by_every_request() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), None).await?;

    assert_eq!(harness.subscriptions().cancel("missing").await.unwrap_err().kind(), &ErrorKind::NotFound);
    assert_eq!(harness.subscriptions().remove("missing", true).await.unwrap_err().kind(), &ErrorKind::NotFound);
    assert_eq!(harness.subscriptions().open_output("missing").await.unwrap_err().kind(), &ErrorKind::NotFound);
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn an_active_subscription_must_be_canceled_before_it_is_removed() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), None).await?;
    let subscription = harness.subscriptions().subscribe(&Harness::hash(), "active.bin").await?;
    std::fs::write(Harness::output_of(dir.path(), "active.bin"), b"someone else")?;

    assert_eq!(harness.subscriptions().remove(&subscription.id, true).await.unwrap_err().kind(), &ErrorKind::Reject);
    assert!(harness.subscriptions().find(&subscription.id).await?.is_some());
    assert_eq!(std::fs::read(Harness::output_of(dir.path(), "active.bin"))?, b"someone else", "nothing was deleted");
    assert_eq!(harness.subscriptions().open_output(&subscription.id).await.unwrap_err().kind(), &ErrorKind::Reject);

    let canceled = harness.subscriptions().cancel(&subscription.id).await?;
    assert_eq!(canceled.status, SubscriptionStatus::Canceled);
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_settled_subscription_keeps_its_output_unless_deletion_is_requested() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), None).await?;

    let kept = harness.subscriptions().subscribe(&Harness::hash(), "kept.bin").await?;
    harness.subscriptions().cancel(&kept.id).await?;
    std::fs::write(Harness::output_of(dir.path(), "kept.bin"), b"kept")?;
    harness.subscriptions().remove(&kept.id, false).await?;
    assert!(harness.subscriptions().find(&kept.id).await?.is_none());
    assert_eq!(std::fs::read(Harness::output_of(dir.path(), "kept.bin"))?, b"kept");

    let dropped = harness.subscriptions().subscribe(&Harness::hash(), "dropped.bin").await?;
    harness.subscriptions().cancel(&dropped.id).await?;
    std::fs::write(Harness::output_of(dir.path(), "dropped.bin"), b"dropped")?;
    harness.subscriptions().remove(&dropped.id, true).await?;
    assert!(harness.subscriptions().find(&dropped.id).await?.is_none());
    assert!(!Harness::output_of(dir.path(), "dropped.bin").exists());

    let absent = harness.subscriptions().subscribe(&Harness::hash(), "absent.bin").await?;
    harness.subscriptions().cancel(&absent.id).await?;
    harness.subscriptions().remove(&absent.id, true).await?;
    assert!(harness.subscriptions().find(&absent.id).await?.is_none(), "a missing output counts as deleted");
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn an_output_that_cannot_be_deleted_keeps_the_row_for_a_retry() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), None).await?;
    let blocked = harness.subscriptions().subscribe(&Harness::hash(), "blocked.bin").await?;
    harness.subscriptions().cancel(&blocked.id).await?;
    let output = Harness::output_of(dir.path(), "blocked.bin");
    std::fs::create_dir(&output)?;

    let error = harness.subscriptions().remove(&blocked.id, true).await.unwrap_err();
    assert_eq!(error.kind(), &ErrorKind::IoError);
    assert!(
        harness.subscriptions().find(&blocked.id).await?.is_some(),
        "the row stays so that the request can be retried"
    );

    std::fs::remove_dir(&output)?;
    harness.subscriptions().remove(&blocked.id, true).await?;
    assert!(harness.subscriptions().find(&blocked.id).await?.is_none());
    harness.engine.shutdown().await;
    Ok(())
}
