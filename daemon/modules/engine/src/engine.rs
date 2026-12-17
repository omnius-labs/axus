use std::{
    path::{Path, PathBuf},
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
            FileExchanger, FileExchangerIntervals, FileExchangerOption, FilePublisher, FileSubscriber, NodeFinder, NodeFinderLocationFinder, NodeFinderOption,
            NodeFinderProfileLocationFinder, NodeFinderRepo, NodeProfileFetcherImpl, ProfileExchanger, ProfileExchangerIntervals, ProfileExchangerOption, ProfileStore,
            ProvidedBlockSet,
        },
        session::{
            SessionAccepter, SessionConnector,
            model::{SessionOption, SessionType},
        },
    },
    model::{NodeFinderIntervals, NodeProfile},
    prelude::*,
    service::{auth::AuthService, library::LibraryService, node::NodeService, profile::ProfileService, publication::PublicationService, subscription::SubscriptionService},
};

/// What a caller chooses when it starts an [`Engine`]. The listener, state directory and the node identity are not options.
#[derive(Debug, Clone, Default)]
pub struct EngineOption {
    pub bootstrap_node_profiles: Vec<NodeProfile>,
    pub node_finder_intervals: NodeFinderIntervals,
    /// 空なら、待ち受けアドレスから広告するアドレスを決める
    pub advertise_addrs: Vec<OmniAddr>,
    pub use_upnp: bool,
    /// The directories a publication may read from. A root that is not a directory fails the start.
    pub library_roots: Vec<PathBuf>,
    /// Where subscription outputs are placed. Defaults to `downloads` under the state directory.
    pub download_dir: Option<PathBuf>,
    /// The most bytes one upload may declare. `None` means no limit.
    pub max_upload_size: Option<u64>,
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
    AuthStore,
    ProfileStore,
    Listener,
    NodeFinder,
    Publication,
    Subscription,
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
    auth: AuthService,
    library: LibraryService,
    node: NodeService,
    publications: PublicationService,
    subscriptions: SubscriptionService,
    profiles: ProfileService,
    shutdown_sequence: ShutdownSequence,
    stopped: AtomicBool,
}

/// The components of a started engine, before they are bound to their stop order.
struct Components {
    auth: AuthService,
    library: LibraryService,
    file_publisher: Arc<FilePublisher>,
    file_subscriber: Arc<FileSubscriber>,
    staging_dir: PathBuf,
    download_dir: PathBuf,
    max_upload_size: Option<u64>,
    node_finder: Arc<NodeFinder>,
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
                auth: components.auth,
                library: components.library.clone(),
                node: NodeService::new(components.node_finder.clone()),
                publications: PublicationService::new(components.file_publisher, components.library.clone(), components.staging_dir, components.max_upload_size),
                subscriptions: SubscriptionService::new(components.file_subscriber, components.download_dir),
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

        // A root that cannot be opened fails the start before any state is created.
        let library = LibraryService::open(&option.library_roots).await?;
        // Callers choose neither directory per request: uploads stage under the state directory and outputs go to the download directory.
        let staging_dir = state_dir.join("uploads");
        let download_dir = option.download_dir.clone().unwrap_or_else(|| state_dir.join("downloads"));
        tokio::fs::create_dir_all(&staging_dir).await?;
        tokio::fs::create_dir_all(&download_dir).await?;

        // The stores come first so that they close last.
        let auth = AuthService::open(&state_dir.join("owner"), clock.clone()).await?;
        sequence.register("auth_store", auth.closer());
        #[cfg(test)]
        Self::inject_failure(deps, StartupStage::AuthStore)?;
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
        // The feature state opens before the exchanger that serves it and closes after it.
        let file_dir = state_dir.join("file_exchanger");
        let file_publisher = FilePublisher::new(&file_dir.join("file_publisher"), tsid_provider.clone(), clock.clone(), sleeper.clone()).await?;
        sequence.register("publication", file_publisher.clone());
        #[cfg(test)]
        Self::inject_failure(deps, StartupStage::Publication)?;
        let file_subscriber = FileSubscriber::new(&file_dir.join("file_subscriber"), tsid_provider, clock.clone(), sleeper.clone()).await?;
        sequence.register("subscription", file_subscriber.clone());
        #[cfg(test)]
        Self::inject_failure(deps, StartupStage::Subscription)?;

        let provided = Arc::new(ProvidedBlockSet::new(vec![file_publisher.clone(), file_subscriber.clone()]));
        let file_exchanger = Arc::new(
            FileExchanger::new(
                session_connector.clone(),
                session_accepter.clone(),
                provided,
                file_subscriber.clone(),
                Arc::new(NodeFinderLocationFinder::new(node_finder.clone())),
                sleeper.clone(),
                rng.clone(),
                FileExchangerOption::default(),
                FileExchangerIntervals::default(),
            )
            .await?,
        );
        sequence.register("file_exchanger", file_exchanger);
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
            auth,
            library,
            file_publisher,
            file_subscriber,
            staging_dir,
            download_dir,
            max_upload_size: option.max_upload_size,
            node_finder,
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

    /// The owner's registration and sessions.
    pub fn auth(&self) -> &AuthService {
        &self.auth
    }

    /// The configured Library roots and the files under them.
    pub fn library(&self) -> &LibraryService {
        &self.library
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
mod tests;
