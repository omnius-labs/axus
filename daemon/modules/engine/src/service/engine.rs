use std::{path::PathBuf, sync::Arc};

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

pub use crate::core::node::node_finder::NodeFinderIntervals;
use crate::{
    base::{
        connection::tcp::{
            accepter::{ConnectionTcpAccepter, ConnectionTcpAccepterImpl},
            connector::{ConnectionTcpConnector, ConnectionTcpConnectorImpl, TcpProxyOption, TcpProxyType},
        },
        lifecycle::Shutdown,
    },
    core::{
        file::{
            exchanger::{FileExchanger, FileExchangerOption, file_exchanger_intervals::FileExchangerIntervals, location_finder::NodeFinderLocationFinder},
            publisher::FilePublisher,
            subscriber::FileSubscriber,
        },
        identity::NodeIdentity,
        node::{
            node_finder::{NodeFinder, NodeFinderOption},
            node_finder_repo::NodeFinderRepo,
            node_profile_fetcher::NodeProfileFetcherImpl,
        },
        profile::{
            exchanger::{ProfileExchanger, ProfileExchangerIntervals, ProfileExchangerOption, location_finder::NodeFinderProfileLocationFinder},
            store::ProfileStore,
        },
        session::{
            accepter::SessionAccepter,
            connector::SessionConnector,
            model::{SessionOption, SessionType},
        },
    },
    model::NodeProfile,
    prelude::*,
    service::{auth::AuthService, file::FileService, library::LibraryService, node::NodeService, profile::ProfileService},
};

/// What the engine needs to open: where its state lives and how it joins the network.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub state_dir: PathBuf,
    /// The directories files may be published from.
    pub library_roots: Vec<PathBuf>,
    /// Largest declared size of an upload in bytes. Zero means no limit.
    pub max_upload_size: i64,
    /// Receives the output of every subscribed file, and is created when it does not exist.
    pub download_dir: PathBuf,
    /// The `host:port` of the P2P listener.
    pub listen_addr: String,
    /// 空なら、待ち受けアドレスから広告するアドレスを決める
    pub advertise_addrs: Vec<OmniAddr>,
    pub use_upnp: bool,
    pub bootstrap_node_profiles: Vec<NodeProfile>,
    pub node_finder_intervals: NodeFinderIntervals,
}

/// One node: the feature services and the components they share, started and stopped together.
pub struct Engine {
    pub auth: Arc<AuthService>,
    pub library: Arc<LibraryService>,
    pub file: FileService,
    pub profile: ProfileService,
    pub node: NodeService,
    started: StartedComponents,
}

/// The started components in the order they started.
///
/// A component starts after the components it uses, so stopping in the reverse order never takes a dependency away from a running one.
#[derive(Default)]
struct StartedComponents(Vec<Arc<dyn Shutdown + Send + Sync>>);

impl StartedComponents {
    /// Records the component and hands it back for its users.
    fn add<T: Shutdown + Send + Sync + 'static>(&mut self, component: Arc<T>) -> Arc<T> {
        self.0.push(component.clone());
        component
    }

    async fn shutdown(&self) {
        for component in self.0.iter().rev() {
            component.shutdown().await;
        }
    }
}

impl Engine {
    pub async fn open(conf: EngineConfig) -> Result<Self> {
        let mut started = StartedComponents::default();
        let result = Self::start(conf, &mut started).await;
        if result.is_err() {
            started.shutdown().await;
        }
        result
    }

    /// Starts the components and records each one in `started`, so that the caller can stop them when a later one fails.
    async fn start(conf: EngineConfig, started: &mut StartedComponents) -> Result<Self> {
        let state_dir = conf.state_dir.as_path();
        // 明示設定の違反は、接続 worker の開始前に返す。
        for profile in &conf.bootstrap_node_profiles {
            profile.to_uri()?;
        }
        NodeProfile::validate_addr_byte_lengths(&conf.advertise_addrs)?;
        let library = Arc::new(LibraryService::open(&conf.library_roots).await?);
        let tcp_accepter = ConnectionTcpAccepterImpl::new(&OmniAddr::from_host_and_port_str(&conf.listen_addr)?, conf.use_upnp).await?;
        let my_addrs = if conf.advertise_addrs.is_empty() {
            tcp_accepter.get_advertised_addrs().await?
        } else {
            conf.advertise_addrs.clone()
        };
        if my_addrs.is_empty() {
            warn!("no address to advertise; other nodes can reach this node only through their bootstrap settings");
        }
        let tcp_accepter: Arc<dyn ConnectionTcpAccepter + Send + Sync> = Arc::new(tcp_accepter);
        let tcp_connector: Arc<dyn ConnectionTcpConnector + Send + Sync> = Arc::new(
            ConnectionTcpConnectorImpl::new(TcpProxyOption {
                typ: TcpProxyType::None,
                addr: None,
            })
            .await?,
        );

        let clock: Arc<dyn Clock + Send + Sync> = Arc::new(ClockUtc);
        let sleeper: Arc<dyn Sleeper + Send + Sync> = Arc::new(SleeperImpl);
        let auth = started.add(Arc::new(AuthService::open(&state_dir.join("owner"), clock.clone()).await?));
        let identity = NodeIdentity::load_or_create(&state_dir.join("identity")).await?;
        let signer = identity.signer();
        let profile_store = started.add(Arc::new(ProfileStore::open(&state_dir.join("profile"), clock.clone()).await?));
        let mut my_addrs = my_addrs;
        if my_addrs.len() > NodeProfile::MAX_WIRE_ADDRS {
            warn!(
                address_count = my_addrs.len(),
                max_address_count = NodeProfile::MAX_WIRE_ADDRS,
                "too many addresses to advertise; truncating node profile"
            );
            my_addrs.truncate(NodeProfile::MAX_WIRE_ADDRS);
        }
        let my_node_profile = NodeProfile::sign(&signer, my_addrs, clock.now())?;
        let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));

        let profile_slots = ProfileExchangerOption::default().session_slots();
        let session_accepter = Arc::new(
            SessionAccepter::new_with_limits(
                tcp_accepter.clone(),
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
        let session_connector = Arc::new(SessionConnector::new(tcp_connector.clone(), signer, clock.clone(), rng.clone(), SessionOption::default()));

        let node_ref_repo_dir = state_dir.join("repo");
        tokio::fs::create_dir_all(&node_ref_repo_dir).await?;

        let node_profile_repo = Arc::new(NodeFinderRepo::new(node_ref_repo_dir.as_os_str().to_str().unwrap(), clock.clone()).await?);
        let bootstrap_node_profiles: Vec<&NodeProfile> = conf.bootstrap_node_profiles.iter().collect();
        node_profile_repo.insert_or_update_node_profiles(&bootstrap_node_profiles).await?;

        let node_profile_fetcher = Arc::new(NodeProfileFetcherImpl::new(&[]));
        let node_finder_dir = state_dir.join("finder");
        tokio::fs::create_dir_all(&node_finder_dir).await?;

        let tsid_provider = Arc::new(Mutex::new(TsidProviderImpl::new(ClockUtc, ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng)), 8)));
        let node_finder = started.add(Arc::new(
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
                    intervals: conf.node_finder_intervals,
                },
            )
            .await?,
        ));

        // 他の node の設定 p2p.bootstrap_nodes に書けるよう、起動時の制約を適用した NodeProfile を記録する
        info!(node_profile = node_finder.my_node_profile().to_uri()?, "node profile");

        let staging_dir = state_dir.join("uploads");
        tokio::fs::create_dir_all(&staging_dir).await?;
        tokio::fs::create_dir_all(&conf.download_dir).await?;
        let file_dir = state_dir.join("file_exchanger");
        let file_publisher = started.add(FilePublisher::new(&file_dir.join("file_publisher"), tsid_provider.clone(), clock.clone(), sleeper.clone()).await?);
        let file_subscriber = started.add(FileSubscriber::new(&file_dir.join("file_subscriber"), tsid_provider, clock.clone(), sleeper.clone()).await?);
        started.add(Arc::new(
            FileExchanger::new(
                file_publisher.clone(),
                file_subscriber.clone(),
                session_connector.clone(),
                session_accepter.clone(),
                Arc::new(NodeFinderLocationFinder::new(node_finder.clone())),
                sleeper,
                rng,
                FileExchangerOption::default(),
                FileExchangerIntervals::default(),
            )
            .await?,
        ));

        let profile_exchanger = started.add(Arc::new(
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
        ));

        Ok(Self {
            auth,
            library: library.clone(),
            file: FileService {
                publisher: file_publisher,
                subscriber: file_subscriber,
                library,
                staging_dir,
                max_upload_size: conf.max_upload_size,
                download_dir: conf.download_dir,
            },
            profile: ProfileService {
                store: profile_store,
                exchanger: profile_exchanger,
            },
            node: NodeService { node_finder },
            started: std::mem::take(started),
        })
    }

    /// Stops the components in the reverse order of their start.
    pub async fn shutdown(&self) {
        self.started.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use testresult::TestResult;

    use omnius_core_omnikit::model::omni_addr::OmniAddr;

    use crate::{
        model::{NodeProfile, Profile},
        protocol::{MessageCodec as _, node_profile::NodeProfileCodec},
        test_support::{TestEngine, Watchdog},
    };

    use super::*;

    // Concurrency: a rejected configuration must not leave workers running, so the test looks for the identity
    // directory, which startup creates before it starts them.
    #[tokio::test]
    async fn oversized_configuration_fails_before_starting_workers() -> TestResult {
        let dir = tempfile::tempdir()?;
        let conf = EngineConfig {
            advertise_addrs: vec![OmniAddr::new("a".repeat(513))],
            ..TestEngine::config(dir.path().to_path_buf(), vec![])
        };
        assert!(Engine::open(conf).await.is_err());
        assert!(!dir.path().join("identity").exists());
        Ok(())
    }

    // Concurrency: a start that fails midway must stop the workers that already run and release their stores, or a retry in the same
    // process finds the stores locked.
    #[tokio::test]
    async fn a_failed_start_releases_the_stores_for_a_retry() -> TestResult {
        let dir = tempfile::tempdir()?;
        let state_dir = dir.path().join("state");
        // The subscriber starts after the Profile store, NodeFinder and the publisher, and a file in place of its directory makes it fail.
        let subscriber_dir = state_dir.join("file_exchanger/file_subscriber");
        tokio::fs::create_dir_all(subscriber_dir.parent().unwrap()).await?;
        tokio::fs::write(&subscriber_dir, b"").await?;
        assert!(Engine::open(TestEngine::config(state_dir.clone(), vec![])).await.is_err());
        assert!(state_dir.join("file_exchanger/file_publisher/blocks/LOCK").is_file());

        tokio::fs::remove_file(&subscriber_dir).await?;
        let engine = Engine::open(TestEngine::config(state_dir.clone(), vec![])).await?;
        engine.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn startup_advertises_the_configured_addresses_up_to_the_wire_limit() -> TestResult {
        let dir = tempfile::tempdir()?;
        let addrs: Vec<_> = (0..12).map(|i| OmniAddr::create_tcp("127.0.0.1".parse().unwrap(), 1000 + i)).collect();
        let conf = EngineConfig {
            advertise_addrs: addrs.clone(),
            ..TestEngine::config(dir.path().join("state"), vec![])
        };
        let engine = Engine::open(conf).await?;
        let profile = engine.node.my_node_profile();
        assert_eq!(profile.addrs(), &addrs[..NodeProfile::MAX_WIRE_ADDRS]);
        assert_eq!(NodeProfileCodec::decode(&NodeProfileCodec::encode(&profile)?)?, profile);
        engine.shutdown().await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn profile_exchanger_fetches_a_profile_between_engines() -> TestResult {
        let dir = tempfile::tempdir()?;
        let owner = Engine::open(TestEngine::config(dir.path().join("owner"), vec![])).await?;
        let owner_profile = owner.profile.active_profile().await?.expect("a fresh node has an active profile");
        let seeker = Engine::open(TestEngine::config(dir.path().join("seeker"), vec![owner.node.my_node_profile()])).await?;

        let fetched = Arc::new(Mutex::new(None::<Profile>));
        Watchdog::wait_for("the seeker fetches the owner's profile", || {
            let seeker = &seeker;
            let id = owner_profile.id();
            let fetched = fetched.clone();
            async move {
                match seeker.profile.fetch_profile(id).await {
                    Ok(profile) => {
                        *fetched.lock() = Some(profile);
                        true
                    }
                    Err(_) => false,
                }
            }
        })
        .await?;
        let fetched = fetched.lock().take().expect("the fetch succeeded");
        assert_eq!(fetched, owner_profile);
        assert_eq!(seeker.profile.stored_profile(owner_profile.id()).await?, Some(owner_profile.clone()));

        let seeker_dir = dir.path().join("seeker");
        seeker.shutdown().await;
        drop(seeker);
        let reopened = Engine::open(TestEngine::config(seeker_dir, vec![])).await?;
        assert_eq!(reopened.profile.stored_profile(owner_profile.id()).await?, Some(owner_profile.clone()));

        reopened.shutdown().await;
        owner.shutdown().await;
        Ok(())
    }
}
