//! Test-only helpers shared by the engine's integration tests.

use std::{future::Future, path::PathBuf, time::Duration};

use async_trait::async_trait;
use jiff::Timestamp;
use parking_lot::Mutex;
use testresult::TestResult;
use tokio::{sync::Semaphore, time::Instant};

use omnius_core_base::sleeper::Sleeper;
use omnius_core_omnikit::{
    generated::omni_sign::{OmniSignType, OmniSigner},
    model::omni_addr::OmniAddr,
};

use crate::{
    model::NodeProfile,
    service::engine::{EngineConfig, NodeFinderIntervals},
};

/// The safety net of a wait in an integration test. It exists to catch a hang, not to assert speed, so it is far
/// larger than any operation the tests perform.
pub(crate) const TEST_WATCHDOG: Duration = Duration::from_secs(120);

/// Waits for a condition under [`TEST_WATCHDOG`] so a test does not decide pass or fail by the speed of the machine.
pub(crate) struct Watchdog;

impl Watchdog {
    /// Waits for a condition and names what was awaited when the watchdog expires.
    pub(crate) async fn wait_for<F, Fut>(label: &str, condition: F) -> TestResult
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        Self::wait_for_with_snapshot(label, condition, || async { String::from("no further state") }).await
    }

    /// Waits for a condition and reports the state built by `snapshot` when the watchdog expires. The snapshot runs
    /// only on timeout, so a test pays nothing for it while it waits.
    pub(crate) async fn wait_for_with_snapshot<F, Fut, S, SFut>(label: &str, mut condition: F, snapshot: S) -> TestResult
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
        S: Fn() -> SFut,
        SFut: Future<Output = String>,
    {
        let deadline = Instant::now() + TEST_WATCHDOG;
        loop {
            if condition().await {
                return Ok(());
            }
            if Instant::now() >= deadline {
                panic!("{label} did not hold within {TEST_WATCHDOG:?}: {}", snapshot().await);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Records every sleep and holds it until the test resumes it, so a test steps through a backoff without waiting for it.
pub(crate) struct RecordingSleeper {
    durations: Mutex<Vec<Duration>>,
    permits: Semaphore,
}

#[async_trait]
impl Sleeper for RecordingSleeper {
    async fn sleep(&self, duration: Duration) {
        self.durations.lock().push(duration);
        if let Ok(permit) = self.permits.acquire().await {
            permit.forget();
        }
    }
}

impl RecordingSleeper {
    pub(crate) fn new() -> Self {
        Self {
            durations: Mutex::new(Vec::new()),
            permits: Semaphore::new(0),
        }
    }

    pub(crate) fn durations(&self) -> Vec<Duration> {
        self.durations.lock().clone()
    }

    pub(crate) fn resume_one(&self) {
        self.permits.add_permits(1);
    }

    /// Waits until the code under test has started its `count`-th sleep.
    pub(crate) async fn wait_count(&self, count: usize) -> TestResult {
        Watchdog::wait_for("the next sleep", || async { self.durations.lock().len() >= count }).await
    }
}

/// Builds node profiles whose key does not matter to the test.
pub(crate) struct TestNodeProfile;

impl TestNodeProfile {
    pub(crate) const FIXED_UPDATED_TIME: i64 = 1_700_000_000;

    /// A signer with a fixed seed, so that the signature bytes are fixed.
    pub(crate) fn signer() -> OmniSigner {
        // PKCS#8 Ed25519 private key.
        let mut key = hex::decode("302e020100300506032b657004220420").unwrap();
        key.extend([7u8; 32]);
        OmniSigner {
            typ: OmniSignType::Ed25519_Sha3_256_Base64Url,
            name: "test".to_owned(),
            key,
        }
    }

    /// A profile signed with a new key.
    pub(crate) fn random(addrs: Vec<OmniAddr>) -> NodeProfile {
        let signer = OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test").unwrap();
        NodeProfile::sign(&signer, addrs, Timestamp::now()).unwrap()
    }
}

/// The configuration of an engine that listens on loopback and looks for peers without the production delays.
pub(crate) struct TestEngine;

impl TestEngine {
    pub(crate) fn config(state_dir: PathBuf, bootstrap_node_profiles: Vec<NodeProfile>) -> EngineConfig {
        EngineConfig {
            download_dir: state_dir.join("downloads"),
            state_dir,
            library_roots: vec![],
            max_upload_size: 0,
            listen_addr: "127.0.0.1:0".to_string(),
            advertise_addrs: vec![],
            use_upnp: false,
            bootstrap_node_profiles,
            node_finder_intervals: NodeFinderIntervals {
                connect: Duration::from_millis(100),
                compute: Duration::from_millis(100),
                // The peer has three cycles to answer the handshake, which has to outlast the wait of its accept worker of one second.
                communicate: Duration::from_millis(500),
                lookup: Duration::from_millis(100),
            },
        }
    }
}
