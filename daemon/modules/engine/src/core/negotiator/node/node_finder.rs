use std::{collections::HashSet, sync::Arc};

use async_trait::async_trait;
use futures::future::join_all;
use parking_lot::Mutex;
use tokio::sync::{Mutex as TokioMutex, mpsc};

use omnius_core_base::{clock::Clock, sleeper::Sleeper};

use crate::{
    base::{
        lifecycle::Shutdown,
        sync::fn_hub::{FnHandle, FnHub},
    },
    core::session::{accepter::SessionAccepter, connector::SessionConnector},
    model::{AssetKey, NodeProfile},
    prelude::*,
    protocol::{MessageCodec, node_profile::NodeProfileCodec},
};

use super::{
    dialed_peers::DialedPeers, location_cache::LocationCache, lookup_registry::LookupRegistry, node_finder_repo::NodeFinderRepo, node_profile_fetcher::NodeProfileFetcher,
    session_registry::SessionRegistry, session_status::SessionStatus, task_accepter::TaskAccepter, task_communicator::TaskCommunicator, task_computer::TaskComputer,
    task_connector::TaskConnector, task_lookup::TaskLookup, want_cache::WantCache,
};

#[allow(dead_code)]
pub struct NodeFinder {
    my_node_profile: Arc<Mutex<NodeProfile>>,
    session_connector: Arc<SessionConnector>,
    session_accepter: Arc<SessionAccepter>,
    node_profile_repo: Arc<NodeFinderRepo>,
    node_profile_fetcher: Arc<dyn NodeProfileFetcher + Send + Sync>,
    clock: Arc<dyn Clock + Send + Sync>,
    sleeper: Arc<dyn Sleeper + Send + Sync>,
    rng: Arc<Mutex<dyn rand::Rng + Send + Sync>>,
    option: NodeFinderOption,

    session_receiver: Arc<TokioMutex<mpsc::Receiver<SessionStatus>>>,
    session_sender: Arc<TokioMutex<mpsc::Sender<SessionStatus>>>,
    sessions: Arc<SessionRegistry>,
    location_cache: Arc<Mutex<LocationCache>>,
    want_cache: Arc<Mutex<WantCache>>,
    dialed_peers: Arc<DialedPeers>,
    connecting_ids: Arc<Mutex<HashSet<Vec<u8>>>>,
    get_want_asset_keys_fn: Arc<FnHub<Vec<AssetKey>, ()>>,
    get_push_asset_keys_fn: Arc<FnHub<Vec<AssetKey>, ()>>,

    task_connectors: Arc<TokioMutex<Vec<Arc<TaskConnector>>>>,
    task_acceptors: Arc<TokioMutex<Vec<Arc<TaskAccepter>>>>,
    task_computer: Arc<TokioMutex<Option<Arc<TaskComputer>>>>,
    task_communicator: Arc<TokioMutex<Option<Arc<TaskCommunicator>>>>,
    task_lookup: Arc<TokioMutex<Option<Arc<TaskLookup>>>>,
}

#[derive(Debug, Clone)]
pub struct NodeFinderOption {
    #[allow(unused)]
    pub state_dir: String,
    pub max_connected_session_count: usize,
    pub max_accepted_session_count: usize,
    pub intervals: NodeFinderIntervals,
}

#[derive(Debug, Clone)]
pub struct NodeFinderIntervals {
    pub connect: std::time::Duration,
    pub compute: std::time::Duration,
    pub communicate: std::time::Duration,
    /// How often the wanted AssetKeys are looked up again.
    pub lookup: std::time::Duration,
}

impl NodeFinderIntervals {
    pub fn receive_timeout(&self) -> std::time::Duration {
        self.communicate * 3
    }
}

impl Default for NodeFinderIntervals {
    fn default() -> Self {
        Self {
            connect: std::time::Duration::from_secs(20),
            compute: std::time::Duration::from_secs(60),
            communicate: std::time::Duration::from_secs(20),
            lookup: std::time::Duration::from_secs(10),
        }
    }
}

impl NodeFinder {
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        my_node_profile: NodeProfile,
        session_connector: Arc<SessionConnector>,
        session_accepter: Arc<SessionAccepter>,
        node_profile_repo: Arc<NodeFinderRepo>,
        node_profile_fetcher: Arc<dyn NodeProfileFetcher + Send + Sync>,
        clock: Arc<dyn Clock + Send + Sync>,
        sleeper: Arc<dyn Sleeper + Send + Sync>,
        rng: Arc<Mutex<dyn rand::Rng + Send + Sync>>,
        option: NodeFinderOption,
    ) -> Result<Self> {
        NodeProfileCodec::encode(&my_node_profile)?;
        let (tx, rx) = mpsc::channel(20);

        let v = Self {
            my_node_profile: Arc::new(Mutex::new(my_node_profile)),
            session_connector,
            session_accepter,
            node_profile_repo,
            node_profile_fetcher,
            clock: clock.clone(),
            sleeper,
            rng,
            option,

            session_receiver: Arc::new(TokioMutex::new(rx)),
            session_sender: Arc::new(TokioMutex::new(tx)),
            sessions: Arc::new(SessionRegistry::new()),
            location_cache: Arc::new(Mutex::new(LocationCache::new(clock.clone()))),
            want_cache: Arc::new(Mutex::new(WantCache::new())),
            dialed_peers: Arc::new(DialedPeers::new()),
            connecting_ids: Arc::new(Mutex::new(HashSet::new())),
            get_want_asset_keys_fn: Arc::new(FnHub::new()),
            get_push_asset_keys_fn: Arc::new(FnHub::new()),

            task_connectors: Arc::new(TokioMutex::new(Vec::new())),
            task_acceptors: Arc::new(TokioMutex::new(Vec::new())),
            task_computer: Arc::new(TokioMutex::new(None)),
            task_communicator: Arc::new(TokioMutex::new(None)),
            task_lookup: Arc::new(TokioMutex::new(None)),
        };
        v.start().await?;

        Ok(v)
    }

    #[allow(unused)]
    pub fn my_node_profile(&self) -> NodeProfile {
        self.my_node_profile.lock().clone()
    }

    #[allow(unused)]
    pub fn listen_want_asset_keys<F>(&self, f: F) -> FnHandle<Vec<AssetKey>, ()>
    where
        F: Fn(&()) -> Vec<AssetKey> + Send + Sync + 'static,
    {
        self.get_want_asset_keys_fn.listener().listen(f)
    }

    #[allow(unused)]
    pub fn listen_push_asset_keys<F>(&self, f: F) -> FnHandle<Vec<AssetKey>, ()>
    where
        F: Fn(&()) -> Vec<AssetKey> + Send + Sync + 'static,
    {
        self.get_push_asset_keys_fn.listener().listen(f)
    }

    async fn start(&self) -> Result<()> {
        for _ in 0..3 {
            let task = TaskConnector::new(
                self.my_node_profile.clone(),
                self.sessions.clone(),
                self.session_sender.clone(),
                self.session_connector.clone(),
                self.dialed_peers.clone(),
                self.connecting_ids.clone(),
                self.node_profile_repo.clone(),
                self.clock.clone(),
                self.sleeper.clone(),
                self.rng.clone(),
                self.option.clone(),
            )
            .await?;
            self.task_connectors.lock().await.push(task);
        }

        for _ in 0..3 {
            let task = TaskAccepter::new(
                self.sessions.clone(),
                self.session_sender.clone(),
                self.session_accepter.clone(),
                self.sleeper.clone(),
                self.option.clone(),
            )
            .await?;
            self.task_acceptors.lock().await.push(task);
        }

        let task = TaskComputer::new(
            self.my_node_profile.clone(),
            self.node_profile_repo.clone(),
            self.node_profile_fetcher.clone(),
            self.sessions.clone(),
            self.location_cache.clone(),
            self.want_cache.clone(),
            self.get_want_asset_keys_fn.caller(),
            self.get_push_asset_keys_fn.caller(),
            self.sleeper.clone(),
            self.rng.clone(),
            self.option.clone(),
        )
        .await?;
        self.task_computer.lock().await.replace(task);

        let lookup_registry = Arc::new(LookupRegistry::new());
        let communicator = TaskCommunicator::new(
            self.my_node_profile.clone(),
            self.sessions.clone(),
            self.session_connector.clone(),
            self.node_profile_repo.clone(),
            self.location_cache.clone(),
            lookup_registry.clone(),
            self.session_receiver.clone(),
            self.clock.clone(),
            self.sleeper.clone(),
            self.option.clone(),
        )
        .await?;
        self.task_communicator.lock().await.replace(communicator.clone());

        let task = TaskLookup::new(
            self.my_node_profile.clone(),
            self.sessions.clone(),
            communicator,
            self.node_profile_repo.clone(),
            self.location_cache.clone(),
            self.want_cache.clone(),
            lookup_registry,
            self.clock.clone(),
            self.sleeper.clone(),
            self.rng.clone(),
            self.option.clone(),
        )
        .await?;
        self.task_lookup.lock().await.replace(task);

        Ok(())
    }

    pub async fn find_node_profile(&self, key: &AssetKey) -> Result<Vec<Arc<NodeProfile>>> {
        let locations = self.location_cache.lock().get(key).to_vec();

        Ok(locations)
    }

    /// Looks the AssetKey up in the network, asking the closest known nodes when the cache has none.
    pub async fn lookup(&self, key: &AssetKey) -> Result<Vec<Arc<NodeProfile>>> {
        let task_lookup = self
            .task_lookup
            .lock()
            .await
            .clone()
            .ok_or_else(|| Error::new(ErrorKind::UnexpectedError).with_message("the lookup task is not running"))?;
        task_lookup.lookup(key).await
    }
}

#[async_trait]
impl Shutdown for NodeFinder {
    async fn shutdown(&self) {
        {
            let mut task_connectors = self.task_connectors.lock().await;
            let task_connectors: Vec<Arc<TaskConnector>> = task_connectors.drain(..).collect();
            join_all(task_connectors.iter().map(|task| task.shutdown())).await;
        }

        {
            let mut task_acceptors = self.task_acceptors.lock().await;
            let task_acceptors: Vec<Arc<TaskAccepter>> = task_acceptors.drain(..).collect();
            join_all(task_acceptors.iter().map(|task| task.shutdown())).await;
        }

        {
            let mut task_computer = self.task_computer.lock().await;
            if let Some(task_computer) = task_computer.take() {
                task_computer.shutdown().await;
            }
        }

        {
            let mut task_lookup = self.task_lookup.lock().await;
            if let Some(task_lookup) = task_lookup.take() {
                task_lookup.shutdown().await;
            }
        }

        {
            let mut task_communicator = self.task_communicator.lock().await;
            if let Some(task_communicator) = task_communicator.take() {
                task_communicator.shutdown().await;
            }
        }

        self.session_accepter.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jiff::Timestamp;
    use rand::{
        SeedableRng as _,
        rngs::{ChaCha20Rng, SysRng},
    };
    use rand_core::UnwrapErr;
    use testresult::TestResult;

    use omnius_core_base::{clock::ClockUtc, sleeper::SleeperImpl};
    use omnius_core_omnikit::{
        generated::{
            omni_hash::{OmniHash, OmniHashAlgorithmType},
            omni_sign::{OmniSignType, OmniSigner},
        },
        model::omni_addr::OmniAddr,
    };

    use crate::{
        base::connection::tcp::{
            accepter::ConnectionTcpAccepterImpl,
            connector::{ConnectionTcpConnectorImpl, TcpProxyOption, TcpProxyType},
        },
        core::{
            negotiator::node::node_profile_fetcher::NodeProfileFetcherImpl,
            session::model::{SessionHandshakeType, SessionOption, SessionType},
        },
        test_support::Watchdog,
    };

    use super::*;

    /// A node whose address is already open, so its profile can be given to other nodes before it starts.
    struct Endpoint {
        tcp_accepter: ConnectionTcpAccepterImpl,
        signer: Arc<OmniSigner>,
        profile: NodeProfile,
    }

    impl Endpoint {
        async fn open() -> TestResult<Self> {
            let tcp_accepter = ConnectionTcpAccepterImpl::new(&OmniAddr::create_tcp("127.0.0.1".parse()?, 0), false).await?;
            let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?);
            let profile = NodeProfile::sign(&signer, tcp_accepter.get_advertised_addrs().await?, Timestamp::now())?;
            Ok(Self { tcp_accepter, signer, profile })
        }

        async fn start(self, bootstrap: &[&NodeProfile]) -> TestResult<TestNode> {
            let dir = tempfile::tempdir()?;
            let state_dir = dir.path().to_str().unwrap();
            let clock = Arc::new(ClockUtc);
            let sleeper = Arc::new(SleeperImpl);
            let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
            let repo = NodeFinderRepo::new(state_dir, clock.clone()).await?;
            repo.insert_or_update_node_profiles(bootstrap).await?;
            let session_accepter = SessionAccepter::new_with_limits(
                Arc::new(self.tcp_accepter),
                self.signer.clone(),
                clock.clone(),
                sleeper.clone(),
                rng.clone(),
                &[SessionType::NodeFinder],
                SessionOption::default(),
                &[],
            )
            .await;
            let proxy = TcpProxyOption {
                typ: TcpProxyType::None,
                addr: None,
            };
            let session_connector = SessionConnector::new(
                Arc::new(ConnectionTcpConnectorImpl::new(proxy).await?),
                self.signer,
                clock.clone(),
                rng.clone(),
                SessionOption::default(),
            );
            let session_accepter = Arc::new(session_accepter);
            let finder = NodeFinder::new(
                self.profile,
                Arc::new(session_connector),
                session_accepter.clone(),
                Arc::new(repo),
                Arc::new(NodeProfileFetcherImpl::new(&[])),
                clock,
                sleeper,
                rng,
                NodeFinderOption {
                    state_dir: state_dir.to_string(),
                    max_connected_session_count: 8,
                    max_accepted_session_count: 8,
                    intervals: NodeFinderIntervals {
                        connect: Duration::from_millis(100),
                        compute: Duration::from_millis(100),
                        // The peer has three cycles to answer the handshake, which has to outlast the wait of its accept
                        // worker of one second and the slow disk writes of a busy CI runner.
                        communicate: Duration::from_secs(5),
                        lookup: Duration::from_millis(100),
                    },
                },
            )
            .await?;
            Ok(TestNode {
                finder,
                session_accepter,
                _dir: dir,
            })
        }
    }

    struct TestNode {
        finder: NodeFinder,
        session_accepter: Arc<SessionAccepter>,
        _dir: tempfile::TempDir,
    }

    impl TestNode {
        async fn peers(&self) -> HashSet<Vec<u8>> {
            self.finder.sessions.ids().await.into_iter().collect()
        }

        /// The direction of the only Session this node holds, or `None` when it holds another number of Sessions.
        async fn handshake_type(&self) -> Option<SessionHandshakeType> {
            let statuses = self.finder.sessions.statuses().await;
            match statuses.as_slice() {
                [(_, status)] => Some(status.session.handshake_type.clone()),
                _ => None,
            }
        }

        async fn shutdown(&self) {
            self.finder.shutdown().await;
            self.session_accepter.shutdown().await;
        }
    }

    // Dialing each other is a race: each side has to close the same one of the two Sessions.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn nodes_that_dial_each_other_keep_one_session() -> TestResult {
        // The order of the dials depends on the timing of the start, so the test starts several pairs.
        for _ in 0..5 {
            let (a, b) = (Endpoint::open().await?, Endpoint::open().await?);
            let (a_profile, b_profile) = (a.profile.clone(), b.profile.clone());
            let (a_bootstrap, b_bootstrap) = ([&b_profile], [&a_profile]);
            let (a, b) = tokio::try_join!(a.start(&a_bootstrap), b.start(&b_bootstrap))?;

            // Both nodes have to settle on the Session the smaller node ID dialed, not only on any one Session.
            let (a_keeps, b_keeps) = if a_profile.id() < b_profile.id() {
                (SessionHandshakeType::Connected, SessionHandshakeType::Accepted)
            } else {
                (SessionHandshakeType::Accepted, SessionHandshakeType::Connected)
            };
            Watchdog::wait_for("the preferred Session on both nodes", || async {
                a.handshake_type().await.as_ref() == Some(&a_keeps) && b.handshake_type().await.as_ref() == Some(&b_keeps)
            })
            .await?;
            // The Session that stays has to outlive the one that is closed.
            for _ in 0..10 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert_eq!((a.handshake_type().await.as_ref(), b.handshake_type().await.as_ref()), (Some(&a_keeps), Some(&b_keeps)));
            }
            tokio::join!(a.shutdown(), b.shutdown());
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_node_finds_and_dials_an_owner_that_only_another_node_knows() -> TestResult {
        let (hub, owner, seeker) = (Endpoint::open().await?, Endpoint::open().await?, Endpoint::open().await?);
        let (hub_profile, owner_profile) = (hub.profile.clone(), owner.profile.clone());
        let hub = hub.start(&[]).await?;
        let owner = owner.start(&[&hub_profile]).await?;
        let seeker = seeker.start(&[&hub_profile]).await?;

        // A node sends its wants and its advertisements only to nodes that are closer to the key, so the key is that of the hub.
        let asset_key = AssetKey {
            typ: "test".to_string(),
            hash: OmniHash {
                typ: OmniHashAlgorithmType::Sha3_256,
                value: hub_profile.id().to_vec(),
            },
        };
        let _push = owner.finder.listen_push_asset_keys({
            let asset_key = asset_key.clone();
            move |_| vec![asset_key.clone()]
        });
        let _want = seeker.finder.listen_want_asset_keys({
            let asset_key = asset_key.clone();
            move |_| vec![asset_key.clone()]
        });

        Watchdog::wait_for("the location of the owner", || async {
            !seeker.finder.find_node_profile(&asset_key).await.unwrap().is_empty()
        })
        .await?;
        let found = seeker.finder.find_node_profile(&asset_key).await?;
        assert!(found.iter().all(|profile| **profile == owner_profile));

        let expected = HashSet::from([hub_profile.id().to_vec(), owner_profile.id().to_vec()]);
        Watchdog::wait_for("a Session with the hub and the owner", || async { seeker.peers().await == expected }).await?;

        tokio::join!(seeker.shutdown(), owner.shutdown(), hub.shutdown());
        Ok(())
    }
}
