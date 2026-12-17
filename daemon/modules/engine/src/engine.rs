use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use chrono::Utc;
use parking_lot::Mutex;
use rand::{
    SeedableRng,
    rngs::{ChaCha20Rng, SysRng},
};
use rand_core::UnwrapErr;

use omnius_core_base::{
    clock::{Clock, ClockUtc},
    sleeper::{Sleeper, SleeperImpl},
    tsid::TsidProviderImpl,
};
use omnius_core_omnikit::model::omni_addr::OmniAddr;

use crate::{
    base::{
        connection::{ConnectionTcpAccepter, ConnectionTcpAccepterImpl, ConnectionTcpConnector, ConnectionTcpConnectorImpl, TcpProxyOption, TcpProxyType},
        runtime::Shutdown,
    },
    core::{
        identity::NodeIdentity,
        negotiator::{
            FileExchanger, FileExchangerIntervals, FileExchangerOption, NodeFinder, NodeFinderLocationFinder, NodeFinderOption, NodeFinderProfileLocationFinder, NodeFinderRepo,
            NodeProfileFetcherImpl, ProfileExchanger, ProfileExchangerIntervals, ProfileExchangerOption, ProfileStore,
        },
        session::{
            SessionAccepter, SessionConnector,
            model::{SessionOption, SessionType},
        },
    },
    model::{NodeFinderIntervals, NodeProfile},
    prelude::*,
    service::{node::NodeService, profile::ProfileService, publication::PublicationService, subscription::SubscriptionService},
};

/// What a caller chooses when it starts an [`Engine`]. The listener, state directory and the node identity are not options.
#[derive(Debug, Clone, Default)]
pub struct EngineOption {
    pub bootstrap_node_profiles: Vec<NodeProfile>,
    pub node_finder_intervals: NodeFinderIntervals,
    /// 空なら、待ち受けアドレスから広告するアドレスを決める
    pub advertise_addrs: Vec<OmniAddr>,
    pub use_upnp: bool,
}

impl EngineOption {
    /// Rejects an explicit setting that cannot work, before any resource is acquired.
    fn validate(&self) -> Result<()> {
        for profile in &self.bootstrap_node_profiles {
            profile.to_uri()?;
        }
        NodeProfile::validate_addr_byte_lengths(&self.advertise_addrs)?;
        Ok(())
    }
}

/// The time, scheduling and randomness an engine shares among its workers.
///
/// Production uses the system clock and an entropy-seeded generator. Only code in this crate can replace them,
/// so a caller outside the crate cannot weaken the randomness that keys and Sessions depend on.
pub(crate) struct EngineDependencies {
    pub clock: Arc<dyn Clock<Utc> + Send + Sync>,
    pub sleeper: Arc<dyn Sleeper + Send + Sync>,
    pub rng: Arc<Mutex<ChaCha20Rng>>,
    #[cfg(test)]
    pub fail_after: Option<StartupStage>,
}

impl EngineDependencies {
    pub fn production() -> Self {
        Self {
            clock: Arc::new(ClockUtc),
            sleeper: Arc::new(SleeperImpl),
            rng: Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng)))),
            #[cfg(test)]
            fail_after: None,
        }
    }
}

/// A point of startup where a test can inject a failure, after the resource of that stage is acquired.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartupStage {
    ProfileStore,
    Listener,
    NodeFinder,
    FileExchanger,
    ProfileExchanger,
}

/// Lets the shared clock drive the TSID provider, which wants an owned clock.
struct SharedClock(Arc<dyn Clock<Utc> + Send + Sync>);

impl Clock<Utc> for SharedClock {
    fn now(&self) -> chrono::DateTime<Utc> {
        self.0.now()
    }
}

#[async_trait]
impl Shutdown for ProfileStore {
    async fn shutdown(&self) {
        ProfileStore::shutdown(self).await;
    }
}

/// The resources acquired so far, in the order they were acquired. Stopping runs the other way round,
/// each step finishing before the next starts, so a worker never outlives what it depends on.
#[derive(Default)]
pub(crate) struct ShutdownSequence {
    steps: Vec<(&'static str, Arc<dyn Shutdown + Send + Sync>)>,
}

impl ShutdownSequence {
    pub fn register(&mut self, name: &'static str, step: Arc<dyn Shutdown + Send + Sync>) {
        self.steps.push((name, step));
    }

    /// The names in the order the steps stop.
    #[cfg(test)]
    pub fn stop_order(&self) -> Vec<&'static str> {
        self.steps.iter().rev().map(|(name, _)| *name).collect()
    }

    pub async fn run(&self) {
        for (_, step) in self.steps.iter().rev() {
            step.shutdown().await;
        }
    }
}

/// Owns one node: its listener, identity, Sessions, lookup, exchange workers and stores.
///
/// Features reach the node through the services this type hands out. Stopping the engine stops the exchange workers
/// before the lookup they use, and closes the stores last.
pub struct Engine {
    #[cfg(test)]
    pub(crate) node_finder: Arc<NodeFinder>,
    #[cfg(test)]
    pub(crate) profile_store: Arc<ProfileStore>,
    node: NodeService,
    publications: PublicationService,
    subscriptions: SubscriptionService,
    profiles: ProfileService,
    shutdown_sequence: ShutdownSequence,
    stopped: AtomicBool,
}

/// The components of a started engine, before they are bound to their stop order.
struct Components {
    node_finder: Arc<NodeFinder>,
    file_exchanger: Arc<FileExchanger>,
    profile_store: Arc<ProfileStore>,
    profile_exchanger: Arc<ProfileExchanger>,
}

impl Engine {
    pub async fn start<S: AsRef<Path>, A: AsRef<str>>(state_dir: S, listen_addr: A, option: EngineOption) -> Result<Self> {
        Self::start_with(state_dir.as_ref(), listen_addr.as_ref(), option, EngineDependencies::production()).await
    }

    pub(crate) async fn start_with(state_dir: &Path, listen_addr: &str, option: EngineOption, deps: EngineDependencies) -> Result<Self> {
        option.validate()?;
        let mut sequence = ShutdownSequence::default();
        match Self::assemble(state_dir, listen_addr, option, &deps, &mut sequence).await {
            Ok(components) => Ok(Self {
                node: NodeService::new(components.node_finder.clone()),
                publications: PublicationService::new(components.file_exchanger.clone()),
                subscriptions: SubscriptionService::new(components.file_exchanger.clone()),
                profiles: ProfileService::new(components.profile_store.clone(), components.profile_exchanger.clone()),
                #[cfg(test)]
                node_finder: components.node_finder,
                #[cfg(test)]
                profile_store: components.profile_store,
                shutdown_sequence: sequence,
                stopped: AtomicBool::new(false),
            }),
            Err(error) => {
                // Release what the failed start acquired, newest first, so the state and the port can be opened again at once.
                sequence.run().await;
                Err(error)
            }
        }
    }

    async fn assemble(state_dir: &Path, listen_addr: &str, option: EngineOption, deps: &EngineDependencies, sequence: &mut ShutdownSequence) -> Result<Components> {
        let listen_addr = OmniAddr::from_host_and_port_str(listen_addr)?;
        let clock = deps.clock.clone();
        let sleeper = deps.sleeper.clone();
        let rng = deps.rng.clone();

        // The stores come first so that they close last.
        let profile_store = Arc::new(ProfileStore::open(&state_dir.join("profile"), clock.clone()).await?);
        sequence.register("profile_store", profile_store.clone());
        #[cfg(test)]
        Self::inject_failure(deps, StartupStage::ProfileStore)?;
        let identity = NodeIdentity::load_or_create(&state_dir.join("identity")).await?;
        let signer = identity.signer();

        let tcp_accepter = Arc::new(ConnectionTcpAccepterImpl::new(&listen_addr, option.use_upnp).await?);
        sequence.register("listener", tcp_accepter.clone());
        let my_addrs = Self::advertised_addrs(&tcp_accepter, &option).await?;
        let tcp_accepter: Arc<dyn ConnectionTcpAccepter + Send + Sync> = tcp_accepter;
        let tcp_connector: Arc<dyn ConnectionTcpConnector + Send + Sync> = Arc::new(
            ConnectionTcpConnectorImpl::new(TcpProxyOption {
                typ: TcpProxyType::None,
                addr: None,
            })
            .await?,
        );
        let profile_slots = ProfileExchangerOption::default().session_slots();
        let session_accepter = Arc::new(
            SessionAccepter::new_with_limits(
                tcp_accepter,
                signer.clone(),
                clock.clone(),
                sleeper.clone(),
                rng.clone(),
                &[SessionType::NodeFinder, SessionType::FileExchanger, SessionType::ProfileExchanger],
                SessionOption::default(),
                &[(SessionType::ProfileExchanger, profile_slots.clone())],
            )
            .await,
        );
        sequence.register("session_accepter", session_accepter.clone());
        #[cfg(test)]
        Self::inject_failure(deps, StartupStage::Listener)?;

        let session_connector = Arc::new(SessionConnector::new(tcp_connector, signer.clone(), clock.clone(), rng.clone(), SessionOption::default()));

        let my_node_profile = NodeProfile::sign(&signer, my_addrs, clock.now())?;
        let node_ref_repo_dir = state_dir.join("repo");
        tokio::fs::create_dir_all(&node_ref_repo_dir).await?;
        let node_profile_repo = Arc::new(NodeFinderRepo::new(node_ref_repo_dir.as_os_str().to_str().unwrap(), clock.clone()).await?);
        let bootstrap_node_profiles: Vec<&NodeProfile> = option.bootstrap_node_profiles.iter().collect();
        node_profile_repo.insert_or_update_node_profiles(&bootstrap_node_profiles).await?;

        let node_profile_fetcher = Arc::new(NodeProfileFetcherImpl::new(&[]));
        let node_finder_dir = state_dir.join("finder");
        tokio::fs::create_dir_all(&node_finder_dir).await?;

        let node_finder = Arc::new(
            NodeFinder::new(
                my_node_profile,
                session_connector.clone(),
                session_accepter.clone(),
                node_profile_repo,
                node_profile_fetcher,
                clock.clone(),
                sleeper.clone(),
                rng.clone(),
                NodeFinderOption {
                    state_dir: node_finder_dir.as_os_str().to_str().unwrap().to_string(),
                    max_connected_session_count: 8,
                    max_accepted_session_count: 8,
                    intervals: option.node_finder_intervals,
                },
            )
            .await?,
        );
        sequence.register("node_finder", node_finder.clone());
        #[cfg(test)]
        Self::inject_failure(deps, StartupStage::NodeFinder)?;

        // 他の node の設定 p2p.bootstrap_nodes に書けるよう、起動時の制約を適用した NodeProfile を記録する
        info!(node_profile = node_finder.my_node_profile().to_uri()?, "node profile");

        let tsid_provider = Arc::new(Mutex::new(TsidProviderImpl::new(SharedClock(clock.clone()), ChaCha20Rng::from_rng(&mut *rng.lock()), 8)));
        let file_exchanger = Arc::new(
            FileExchanger::new(
                session_connector.clone(),
                session_accepter.clone(),
                Arc::new(NodeFinderLocationFinder::new(node_finder.clone())),
                tsid_provider,
                clock.clone(),
                sleeper.clone(),
                rng.clone(),
                FileExchangerOption::new(state_dir.join("file_exchanger")),
                FileExchangerIntervals::default(),
            )
            .await?,
        );
        sequence.register("file_exchanger", file_exchanger.clone());
        #[cfg(test)]
        Self::inject_failure(deps, StartupStage::FileExchanger)?;

        let profile_exchanger = Arc::new(
            ProfileExchanger::new_with_slots(
                profile_store.clone(),
                session_connector,
                session_accepter,
                Arc::new(NodeFinderProfileLocationFinder::new(node_finder.clone())),
                clock,
                profile_slots,
                ProfileExchangerIntervals::default(),
            )
            .await?,
        );
        sequence.register("profile_exchanger", profile_exchanger.clone());
        #[cfg(test)]
        Self::inject_failure(deps, StartupStage::ProfileExchanger)?;

        Ok(Components {
            node_finder,
            file_exchanger,
            profile_store,
            profile_exchanger,
        })
    }

    /// The addresses the node advertises: the configured ones, or those the listener can be reached at, within the wire limit.
    async fn advertised_addrs(tcp_accepter: &ConnectionTcpAccepterImpl, option: &EngineOption) -> Result<Vec<OmniAddr>> {
        let mut my_addrs = if option.advertise_addrs.is_empty() {
            tcp_accepter.get_advertised_addrs().await?
        } else {
            option.advertise_addrs.clone()
        };
        if my_addrs.is_empty() {
            warn!("no address to advertise; other nodes can reach this node only through their bootstrap settings");
        }
        if my_addrs.len() > NodeProfile::MAX_WIRE_ADDRS {
            warn!(
                address_count = my_addrs.len(),
                max_address_count = NodeProfile::MAX_WIRE_ADDRS,
                "too many addresses to advertise; truncating node profile"
            );
            my_addrs.truncate(NodeProfile::MAX_WIRE_ADDRS);
        }
        Ok(my_addrs)
    }

    #[cfg(test)]
    fn inject_failure(deps: &EngineDependencies, stage: StartupStage) -> Result<()> {
        if deps.fail_after == Some(stage) {
            return Err(Error::new(ErrorKind::UnexpectedError).with_message(format!("injected failure after {stage:?}")));
        }
        Ok(())
    }

    /// The local node's identity as other nodes see it.
    pub fn node(&self) -> &NodeService {
        &self.node
    }

    pub fn publications(&self) -> &PublicationService {
        &self.publications
    }

    pub fn subscriptions(&self) -> &SubscriptionService {
        &self.subscriptions
    }

    pub fn profiles(&self) -> &ProfileService {
        &self.profiles
    }

    /// The names of the stop steps in the order they run.
    #[cfg(test)]
    pub(crate) fn stop_order(&self) -> Vec<&'static str> {
        self.shutdown_sequence.stop_order()
    }

    /// Stops the exchange workers, then the lookup and Sessions they use, and closes the stores last. Later calls do nothing.
    pub async fn shutdown(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shutdown_sequence.run().await;
    }
}

#[cfg(test)]
mod tests {
    use std::{net::TcpListener, sync::Arc};

    use async_trait::async_trait;
    use parking_lot::Mutex;
    use rand::{Rng as _, rngs::ChaCha20Rng};
    use testresult::TestResult;

    use omnius_core_omnikit::model::omni_addr::OmniAddr;

    use omnius_core_base::clock::ClockUtc;

    use crate::{
        base::connection::{ConnectionTcpConnectorImpl, TcpProxyOption, TcpProxyType},
        core::{
            identity::NodeIdentity,
            session::{
                SessionConnector,
                model::{SessionOption, SessionType},
            },
        },
        model::{AppendContentResult, PublicationStatus, SubscriptionStatus},
        test_support::{TEST_WATCHDOG, Watchdog},
    };

    use super::*;

    const ALL_STAGES: [StartupStage; 5] = [
        StartupStage::ProfileStore,
        StartupStage::Listener,
        StartupStage::NodeFinder,
        StartupStage::FileExchanger,
        StartupStage::ProfileExchanger,
    ];

    fn free_port() -> std::io::Result<u16> {
        Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
    }

    fn failing_after(stage: StartupStage) -> EngineDependencies {
        EngineDependencies {
            fail_after: Some(stage),
            ..EngineDependencies::production()
        }
    }

    #[tokio::test]
    async fn invalid_configuration_starts_no_worker() -> TestResult {
        let dir = tempfile::tempdir()?;
        let oversized = EngineOption {
            advertise_addrs: vec![OmniAddr::new("a".repeat(513))],
            ..Default::default()
        };
        assert!(Engine::start(dir.path(), "127.0.0.1:0", oversized).await.is_err());
        assert!(Engine::start(dir.path(), "not-an-addr", EngineOption::default()).await.is_err());
        // Nothing was acquired, so not even the state directory was touched.
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn a_failure_after_any_stage_releases_the_state_and_the_port() -> TestResult {
        for stage in ALL_STAGES {
            let dir = tempfile::tempdir()?;
            let state_dir = dir.path().join("node");
            let addr = format!("127.0.0.1:{}", free_port()?);

            let error = Engine::start_with(&state_dir, &addr, EngineOption::default(), failing_after(stage)).await;
            assert!(error.is_err(), "{stage:?}");

            // The same state and the same listener can be opened at once, so no worker, store or socket was left behind.
            let engine = Engine::start(&state_dir, &addr, EngineOption::default()).await?;
            assert!(engine.profile_store.active().await?.is_some(), "{stage:?}");
            engine.shutdown().await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_start_leaves_the_listener_unbound() -> TestResult {
        let dir = tempfile::tempdir()?;
        let port = free_port()?;
        let addr = format!("127.0.0.1:{port}");
        assert!(
            Engine::start_with(&dir.path().join("node"), &addr, EngineOption::default(), failing_after(StartupStage::FileExchanger))
                .await
                .is_err()
        );
        // Binding the port ourselves proves that the failed engine no longer holds it.
        drop(TcpListener::bind(&addr)?);
        Ok(())
    }

    #[tokio::test]
    async fn a_normal_shutdown_releases_the_listener_and_the_state() -> TestResult {
        let dir = tempfile::tempdir()?;
        let state_dir = dir.path().join("node");
        let addr = format!("127.0.0.1:{}", free_port()?);
        let engine = Engine::start(&state_dir, &addr, EngineOption::default()).await?;
        engine.shutdown().await;
        // A second call has nothing left to stop.
        engine.shutdown().await;
        assert!(engine.profile_store.active().await.is_err(), "the profile store is closed");
        // The engine value is still alive, yet the port is free because the Session accepter stopped.
        drop(TcpListener::bind(&addr)?);
        // The block stores release their file locks when the engine value is dropped, as at process exit.
        drop(engine);
        let reopened = Engine::start(&state_dir, &addr, EngineOption::default()).await?;
        reopened.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn the_stores_close_after_the_workers_that_use_them() -> TestResult {
        let dir = tempfile::tempdir()?;
        let engine = Engine::start(dir.path().join("node"), "127.0.0.1:0", EngineOption::default()).await?;
        assert_eq!(
            engine.stop_order(),
            ["profile_exchanger", "file_exchanger", "node_finder", "session_accepter", "listener", "profile_store"]
        );
        engine.shutdown().await;
        Ok(())
    }

    struct Recorder {
        name: &'static str,
        log: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Shutdown for Recorder {
        async fn shutdown(&self) {
            self.log.lock().push(format!("{} begin", self.name));
            tokio::task::yield_now().await;
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            self.log.lock().push(format!("{} end", self.name));
        }
    }

    #[tokio::test]
    async fn each_step_finishes_before_the_one_acquired_before_it_begins() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut sequence = ShutdownSequence::default();
        for name in ["store", "finder", "exchanger"] {
            sequence.register(name, Arc::new(Recorder { name, log: log.clone() }));
        }
        assert_eq!(sequence.stop_order(), ["exchanger", "finder", "store"]);
        sequence.run().await;
        assert_eq!(*log.lock(), ["exchanger begin", "exchanger end", "finder begin", "finder end", "store begin", "store end"]);
    }

    #[tokio::test]
    async fn injected_dependencies_drive_the_node_without_weakening_production_entropy() -> TestResult {
        let dir = tempfile::tempdir()?;
        let clock = Arc::new(omnius_core_base::clock::FakeClockUtc::new(chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap()));
        let deps = EngineDependencies {
            clock: clock.clone(),
            rng: Arc::new(Mutex::new(ChaCha20Rng::seed_from_u64(7))),
            ..EngineDependencies::production()
        };
        let engine = Engine::start_with(&dir.path().join("node"), "127.0.0.1:0", EngineOption::default(), deps).await?;
        assert_eq!(engine.node_finder.my_node_profile().updated_time(), 1_700_000_000);
        engine.shutdown().await;

        // The public entry point takes no clock or generator, so a caller outside the crate always gets the entropy source.
        let first = EngineDependencies::production();
        let second = EngineDependencies::production();
        assert_ne!(first.rng.lock().next_u64(), second.rng.lock().next_u64());
        Ok(())
    }

    fn fast_option(bootstrap_node_profiles: Vec<NodeProfile>) -> EngineOption {
        EngineOption {
            bootstrap_node_profiles,
            node_finder_intervals: NodeFinderIntervals {
                connect: std::time::Duration::from_millis(100),
                compute: std::time::Duration::from_millis(100),
                communicate: std::time::Duration::from_millis(500),
                lookup: std::time::Duration::from_millis(100),
            },
            ..Default::default()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_engines_exchange_a_file_without_an_http_server() -> TestResult {
        let dir = tempfile::tempdir()?;
        let publisher = Engine::start(dir.path().join("publisher"), "127.0.0.1:0", fast_option(vec![])).await?;
        let subscriber = Engine::start(dir.path().join("subscriber"), "127.0.0.1:0", fast_option(vec![publisher.node().my_node_profile()])).await?;

        let content: Vec<u8> = (0..300_000_u32).map(|i| (i % 253) as u8).collect();
        let staging = dir.path().join("staging");
        let publication = publisher.publications().create(&staging, "shared.bin", content.len() as i64).await?;
        let accepted = publisher.publications().append_content(&publication.id, 0, content.clone().into()).await?;
        assert_eq!(
            accepted,
            AppendContentResult::Accepted {
                received_bytes: content.len() as i64
            }
        );

        let committed = Arc::new(Mutex::new(None));
        Watchdog::wait_for("the publication commits", || {
            let (publisher, id, committed) = (publisher.publications().clone(), publication.id.clone(), committed.clone());
            async move {
                match publisher.get(&id).await.unwrap() {
                    Some(publication) if publication.status == PublicationStatus::Committed => {
                        *committed.lock() = publication.root_hash;
                        true
                    }
                    _ => false,
                }
            }
        })
        .await?;
        let root_hash = committed.lock().take().expect("a committed publication has a root hash");

        let output_dir = dir.path().join("downloads");
        std::fs::create_dir_all(&output_dir)?;
        let output = output_dir.join("shared.bin");
        let id = subscriber.subscriptions().subscribe(&root_hash, output.to_str().unwrap()).await?;
        Watchdog::wait_for("the subscription completes", || {
            let (subscriptions, id) = (subscriber.subscriptions().clone(), id.clone());
            async move {
                subscriptions
                    .find(&id)
                    .await
                    .unwrap()
                    .is_some_and(|subscription| subscription.status == SubscriptionStatus::Completed)
            }
        })
        .await?;
        assert_eq!(std::fs::read(&output)?, content);
        let subscription = subscriber.subscriptions().find(&id).await?.unwrap();
        assert_eq!(subscription.block_count_downloaded, subscription.block_count_total);

        subscriber.shutdown().await;
        publisher.shutdown().await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_engines_fetch_a_signed_profile_without_an_http_server() -> TestResult {
        let dir = tempfile::tempdir()?;
        let owner = Engine::start(dir.path().join("owner"), "127.0.0.1:0", fast_option(vec![])).await?;
        let owner_profile = owner.profiles().active().await?.expect("a fresh node has an active profile");
        let seeker = Engine::start(dir.path().join("seeker"), "127.0.0.1:0", fast_option(vec![owner.node().my_node_profile()])).await?;

        let fetched = Arc::new(Mutex::new(None));
        Watchdog::wait_for("the seeker fetches the owner's profile", || {
            let (profiles, id, fetched) = (seeker.profiles().clone(), owner_profile.id().clone(), fetched.clone());
            async move {
                match profiles.fetch(&id).await {
                    Ok(profile) => {
                        *fetched.lock() = Some(profile);
                        true
                    }
                    Err(_) => false,
                }
            }
        })
        .await?;
        assert_eq!(fetched.lock().take(), Some(owner_profile.clone()));
        assert_eq!(seeker.profiles().stored(owner_profile.id()).await?, Some(owner_profile));

        seeker.shutdown().await;
        owner.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn both_exchanges_share_the_node_identity_and_listener_of_one_engine() -> TestResult {
        let dir = tempfile::tempdir()?;
        let engine = Engine::start(dir.path().join("node"), "127.0.0.1:0", fast_option(vec![])).await?;
        let node_profile = engine.node().my_node_profile();
        assert_eq!(node_profile.addrs().len(), 1, "one listener is advertised");

        let signer = NodeIdentity::load_or_create(dir.path().join("client").as_path()).await?.signer();
        let connector = SessionConnector::new(
            Arc::new(
                ConnectionTcpConnectorImpl::new(TcpProxyOption {
                    typ: TcpProxyType::None,
                    addr: None,
                })
                .await?,
            ),
            signer,
            Arc::new(ClockUtc),
            Arc::new(Mutex::new(ChaCha20Rng::seed_from_u64(1))),
            SessionOption::default(),
        );
        let addr = &node_profile.addrs()[0];
        let files = tokio::time::timeout(TEST_WATCHDOG, connector.connect(addr, &SessionType::FileExchanger)).await??;
        let profiles = tokio::time::timeout(TEST_WATCHDOG, connector.connect(addr, &SessionType::ProfileExchanger)).await??;
        assert_eq!(files.cert.public_key, profiles.cert.public_key, "both uses present the same node identity");
        assert_eq!(files.address, profiles.address);

        engine.shutdown().await;
        Ok(())
    }
}
