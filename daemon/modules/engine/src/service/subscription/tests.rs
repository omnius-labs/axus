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
    assert_eq!(subscription.output_path, dir.path().join("node/downloads/out.bin"));
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn the_output_goes_under_the_configured_download_directory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let configured = dir.path().join("elsewhere");
    let harness = Harness::start(dir.path(), Some(configured.clone())).await?;

    let subscription = harness.subscriptions().subscribe(&Harness::hash(), "out.bin").await?;
    assert_eq!(subscription.output_path, configured.join("out.bin"));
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
