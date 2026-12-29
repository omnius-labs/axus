use std::{collections::HashSet, sync::Arc};

use async_trait::async_trait;
use parking_lot::Mutex;
use rand::seq::IndexedRandom;
use tokio::{
    select,
    sync::{Mutex as TokioMutex, mpsc},
};
use tracing::{debug, warn};

use omnius_core_base::{clock::Clock, sleeper::Sleeper};

use crate::{
    base::lifecycle::{Shutdown, task_group::TaskGroup},
    core::session::{
        connector::SessionConnector,
        model::{SessionHandshakeType, SessionType},
    },
    model::NodeProfile,
    prelude::*,
};

use super::{
    dialed_peers::DialedPeers,
    node_finder::NodeFinderOption,
    node_finder_repo::{KnownNode, NodeFinderRepo},
    session_registry::SessionRegistry,
    session_status::SessionStatus,
};

pub struct TaskConnector {
    my_node_profile: Arc<Mutex<NodeProfile>>,
    sessions: Arc<SessionRegistry>,
    session_sender: Arc<TokioMutex<mpsc::Sender<SessionStatus>>>,
    session_connector: Arc<SessionConnector>,
    dialed_peers: Arc<DialedPeers>,
    connecting_ids: Arc<Mutex<HashSet<Vec<u8>>>>,
    node_profile_repo: Arc<NodeFinderRepo>,
    clock: Arc<dyn Clock + Send + Sync>,
    sleeper: Arc<dyn Sleeper + Send + Sync>,
    rng: Arc<Mutex<dyn rand::Rng + Send + Sync>>,
    option: NodeFinderOption,
    tasks: TaskGroup,
}

#[async_trait]
impl Shutdown for TaskConnector {
    async fn shutdown(&self) {
        self.tasks.shutdown().await;
    }
}

impl TaskConnector {
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        my_node_profile: Arc<Mutex<NodeProfile>>,
        sessions: Arc<SessionRegistry>,
        session_sender: Arc<TokioMutex<mpsc::Sender<SessionStatus>>>,
        session_connector: Arc<SessionConnector>,
        dialed_peers: Arc<DialedPeers>,
        connecting_ids: Arc<Mutex<HashSet<Vec<u8>>>>,
        node_profile_repo: Arc<NodeFinderRepo>,
        clock: Arc<dyn Clock + Send + Sync>,
        sleeper: Arc<dyn Sleeper + Send + Sync>,
        rng: Arc<Mutex<dyn rand::Rng + Send + Sync>>,
        option: NodeFinderOption,
    ) -> Result<Arc<Self>> {
        let v = Arc::new(Self {
            my_node_profile,
            sessions,
            session_sender,
            session_connector,
            dialed_peers,
            connecting_ids,
            node_profile_repo,
            clock,
            sleeper,
            option,
            rng,
            tasks: TaskGroup::new(),
        });

        v.clone().start().await?;

        Ok(v)
    }

    async fn start(self: Arc<Self>) -> Result<()> {
        let this = self.clone();
        if !self.tasks.spawn(async move {
            let token = this.tasks.token();
            while !token.is_cancelled() {
                select! {
                    _ = async {
                        this.sleeper.sleep(this.option.intervals.connect).await;
                        let res = this.connect().await;
                        if let Err(e) = res {
                            // 候補が無いのは小さな network では常態なので、警告にしない
                            if e.kind() == &ErrorKind::NotFound {
                                debug!(error_message = e.to_string(), "no node profile to connect");
                            } else {
                                warn!(error_message = e.to_string(), "connect failed");
                            }
                        }
                    } => {}
                    _ = token.cancelled() => break,
                }
            }
        }) {
            return Err(Error::new(ErrorKind::UnexpectedError).with_message("failed to start the connect task"));
        }

        Ok(())
    }

    async fn connect(&self) -> Result<()> {
        let session_count = self.sessions.count_by_handshake_type(&SessionHandshakeType::Connected).await;
        if session_count >= self.option.max_connected_session_count {
            return Ok(());
        }

        let excluded_ids: HashSet<Vec<u8>> = {
            let v1: Vec<Vec<u8>> = self.dialed_peers.ids();
            let v2: Vec<Vec<u8>> = self.sessions.ids().await;
            let my_id = self.my_node_profile.lock().id().to_vec();
            v1.into_iter().chain(v2).chain([my_id]).collect()
        };

        let now = self.clock.now();
        let known_nodes: Vec<KnownNode> = self
            .node_profile_repo
            .fetch_node_profiles()
            .await?
            .into_iter()
            // 失敗した node は待ち時間が過ぎるまで候補にしない
            .filter(|known| known.is_due(now))
            .filter(|known| !excluded_ids.contains(known.profile.id()))
            .collect();

        // 同じ node の TaskConnector が同じ相手へ同時に接続しないよう、相手の選択と予約を 1 つの lock の中で行う
        let node_profile = {
            let mut connecting_ids = self.connecting_ids.lock();
            let candidates: Vec<&KnownNode> = known_nodes.iter().filter(|known| !connecting_ids.contains(known.profile.id())).collect();
            let node_profile = {
                let mut rng = self.rng.lock();
                candidates
                    .choose(&mut *rng)
                    .ok_or_else(|| Error::new(ErrorKind::NotFound).with_message("node profile is not found"))?
                    .profile
                    .clone()
            };
            connecting_ids.insert(node_profile.id().to_vec());
            node_profile
        };

        let result = self.connect_node(&node_profile).await;
        self.connecting_ids.lock().remove(node_profile.id());
        result
    }

    async fn connect_node(&self, node_profile: &NodeProfile) -> Result<()> {
        for addr in node_profile.addrs().iter() {
            if let Ok(session) = self.session_connector.connect(addr, &SessionType::NodeFinder).await {
                // 公開済みの addr は古くなり得るため、別の node が応答した接続は採用しない
                if !session.is_signed_by(node_profile) {
                    warn!(address = addr.to_string(), "the peer's key does not match the node profile");
                    continue;
                }
                let status = SessionStatus::new(session).with_dialed_peer(self.dialed_peers.reserve(node_profile.id()));
                self.session_sender
                    .lock()
                    .await
                    .send(status)
                    .await
                    .map_err(|e| Error::from_error(e, ErrorKind::UnexpectedError))?;

                return Ok(());
            }
        }

        // 全 addr で繋がらなかったので、次に試すまでの待ち時間を伸ばす
        self.node_profile_repo.mark_unreachable(node_profile.id()).await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, sync::Arc};

    use async_trait::async_trait;
    use futures::{StreamExt as _, stream::FuturesUnordered};
    use jiff::Timestamp;
    use parking_lot::Mutex;
    use rand::{
        SeedableRng as _,
        rngs::{ChaCha20Rng, SysRng},
    };
    use rand_core::UnwrapErr;
    use testresult::TestResult;
    use tokio::net::TcpStream;
    use tokio::sync::{Mutex as TokioMutex, Semaphore, mpsc};

    use omnius_core_base::{
        clock::{Clock, ClockUtc},
        sleeper::SleeperImpl,
    };
    use omnius_core_omnikit::generated::omni_sign::{OmniSignType, OmniSigner};
    use omnius_core_omnikit::model::omni_addr::OmniAddr;

    use crate::{
        base::{
            connection::tcp::{
                accepter::ConnectionTcpAccepterImpl,
                connector::{ConnectionTcpConnector, ConnectionTcpConnectorImpl, TcpProxyOption, TcpProxyType},
            },
            lifecycle::Shutdown as _,
        },
        core::{
            negotiator::node::{
                dialed_peers::DialedPeers,
                node_finder::{NodeFinderIntervals, NodeFinderOption},
                node_finder_repo::NodeFinderRepo,
                session_registry::SessionRegistry,
                session_status::SessionStatus,
            },
            session::{
                accepter::SessionAccepter,
                connector::SessionConnector,
                model::{SessionOption, SessionType},
            },
        },
        model::NodeProfile,
        prelude::*,
        test_support::{TEST_WATCHDOG, TestNodeProfile},
    };

    use super::TaskConnector;

    #[tokio::test]
    async fn connect_skips_own_node_profile() -> TestResult {
        let dir = tempfile::tempdir()?;
        let my_node_profile = node_profile(1);
        let tcp_connector = Arc::new(CountingTcpConnector::default());
        let task = create_task_connector(
            dir.path().to_str().unwrap(),
            &my_node_profile,
            &[&my_node_profile],
            tcp_connector.clone(),
            Arc::new(Mutex::new(HashSet::new())),
        )
        .await?;

        let err = tokio::time::timeout(TEST_WATCHDOG, task.connect()).await?.unwrap_err();
        assert_eq!(err.kind(), &ErrorKind::NotFound);
        assert_eq!(tcp_connector.count(), 0);

        task.shutdown().await;

        Ok(())
    }

    // Concurrency: connectors that run at the same time share the reservations, and one that is left behind blocks the node forever.
    #[tokio::test]
    async fn concurrent_connects_do_not_target_the_same_node() -> TestResult {
        let dir = tempfile::tempdir()?;
        let my_node_profile = node_profile(1);
        let other_node_profile = node_profile(2);
        let tcp_connector = Arc::new(CountingTcpConnector::default());
        let connecting_ids = Arc::new(Mutex::new(HashSet::new()));

        let mut tasks = Vec::new();
        for i in 0..3 {
            let state_dir = dir.path().join(i.to_string());
            std::fs::create_dir_all(&state_dir)?;
            let task = create_task_connector(
                state_dir.to_str().unwrap(),
                &my_node_profile,
                &[&other_node_profile],
                tcp_connector.clone(),
                connecting_ids.clone(),
            )
            .await?;
            tasks.push(task);
        }

        // The dial is held, so the two other connectors choose while it is in progress.
        let mut results: FuturesUnordered<_> = tasks.iter().map(|task| task.connect()).collect();
        for _ in 0..2 {
            let result = tokio::time::timeout(TEST_WATCHDOG, results.next()).await?.expect("three connects are running");
            assert_eq!(result.unwrap_err().kind(), &ErrorKind::NotFound);
        }
        assert_eq!(tcp_connector.count(), 1);

        tcp_connector.gate.add_permits(1);
        tokio::time::timeout(TEST_WATCHDOG, results.next()).await?.expect("the dial is running")?;
        assert!(connecting_ids.lock().is_empty());

        drop(results);
        for task in tasks {
            task.shutdown().await;
        }

        Ok(())
    }

    // Concurrency: a dial that reached another node must not keep the reservation of the node it was meant for.
    #[tokio::test]
    async fn a_node_answering_at_the_address_of_another_node_is_not_recorded_as_connected() -> TestResult {
        // The answering node listens at the address and proves its own key.
        let answering = ListeningNode::start("answering").await?;
        // The candidate is another node that used to listen at the address.
        let candidate_signer = OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "candidate")?;
        let candidate = NodeProfile::sign(&candidate_signer, answering.profile.addrs().to_vec(), Timestamp::now())?;
        let mut dialing = DialingNode::start(&candidate).await?;

        dialing.task.connect().await?;

        assert!(dialing.dialed_peers.ids().is_empty());
        assert!(dialing.session_receiver.try_recv().is_err());
        dialing.task.shutdown().await;
        answering.session_accepter.shutdown().await;
        Ok(())
    }

    // Concurrency: a reservation that outlives its Session keeps the peer from being dialed again.
    #[tokio::test]
    async fn a_dialed_peer_is_released_when_the_session_ends() -> TestResult {
        let peer = ListeningNode::start("peer").await?;
        let mut dialing = DialingNode::start(&peer.profile).await?;

        dialing.task.connect().await?;
        let status = dialing.session_receiver.try_recv()?;
        assert_eq!(dialing.dialed_peers.ids(), vec![peer.profile.id().to_vec()]);

        // The Session ends before it registers, as it does when its handshake fails.
        drop(status);
        assert!(dialing.dialed_peers.ids().is_empty());

        // The peer is a candidate again, so the next cycle dials it instead of finding no node to connect.
        dialing.task.connect().await?;
        let _status = dialing.session_receiver.try_recv()?;

        dialing.task.shutdown().await;
        peer.session_accepter.shutdown().await;
        Ok(())
    }

    /// A node that accepts Sessions for NodeFinder and proves the key of its profile.
    struct ListeningNode {
        session_accepter: SessionAccepter,
        profile: NodeProfile,
    }

    impl ListeningNode {
        async fn start(name: &str) -> TestResult<Self> {
            let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, name)?);
            let tcp_accepter = ConnectionTcpAccepterImpl::new(&OmniAddr::create_tcp("127.0.0.1".parse()?, 0), false).await?;
            let profile = NodeProfile::sign(&signer, tcp_accepter.get_advertised_addrs().await?, Timestamp::now())?;
            let session_accepter = SessionAccepter::new_with_limits(
                Arc::new(tcp_accepter),
                signer,
                Arc::new(ClockUtc),
                Arc::new(SleeperImpl),
                Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng)))),
                &[SessionType::NodeFinder],
                SessionOption::default(),
                &[],
            )
            .await;
            Ok(Self { session_accepter, profile })
        }
    }

    /// A connector over TCP that knows one node.
    struct DialingNode {
        task: Arc<TaskConnector>,
        dialed_peers: Arc<DialedPeers>,
        session_receiver: mpsc::Receiver<SessionStatus>,
        _dir: tempfile::TempDir,
    }

    impl DialingNode {
        async fn start(candidate: &NodeProfile) -> TestResult<Self> {
            let dir = tempfile::tempdir()?;
            let state_dir = dir.path().to_str().unwrap();
            let clock: Arc<dyn Clock + Send + Sync> = Arc::new(ClockUtc);
            let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
            let tcp_connector = Arc::new(
                ConnectionTcpConnectorImpl::new(TcpProxyOption {
                    typ: TcpProxyType::None,
                    addr: None,
                })
                .await?,
            );
            let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "mine")?);
            let my_node_profile = NodeProfile::sign(&signer, vec![], clock.now())?;
            let node_profile_repo = Arc::new(NodeFinderRepo::new(state_dir, clock.clone()).await?);
            node_profile_repo.insert_or_update_node_profiles(&[candidate]).await?;
            let dialed_peers = Arc::new(DialedPeers::new());
            let (session_sender, session_receiver) = mpsc::channel(20);
            let task = TaskConnector::new(
                Arc::new(Mutex::new(my_node_profile)),
                Arc::new(SessionRegistry::new()),
                Arc::new(TokioMutex::new(session_sender)),
                Arc::new(SessionConnector::new(tcp_connector, signer, clock.clone(), rng.clone(), SessionOption::default())),
                dialed_peers.clone(),
                Arc::new(Mutex::new(HashSet::new())),
                node_profile_repo,
                clock,
                Arc::new(SleeperImpl),
                rng,
                NodeFinderOption {
                    state_dir: state_dir.to_string(),
                    max_connected_session_count: 3,
                    max_accepted_session_count: 3,
                    intervals: NodeFinderIntervals::default(),
                },
            )
            .await?;
            Ok(Self {
                task,
                dialed_peers,
                session_receiver,
                _dir: dir,
            })
        }
    }

    async fn create_task_connector(
        state_dir: &str,
        my_node_profile: &NodeProfile,
        node_profiles: &[&NodeProfile],
        tcp_connector: Arc<CountingTcpConnector>,
        connecting_ids: Arc<Mutex<HashSet<Vec<u8>>>>,
    ) -> Result<Arc<TaskConnector>> {
        let clock: Arc<dyn Clock + Send + Sync> = Arc::new(ClockUtc);
        let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
        let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?);

        let node_profile_repo = Arc::new(NodeFinderRepo::new(state_dir, clock.clone()).await?);
        node_profile_repo.insert_or_update_node_profiles(node_profiles).await?;

        let (session_sender, _session_receiver) = mpsc::channel(20);

        TaskConnector::new(
            Arc::new(Mutex::new(my_node_profile.clone())),
            Arc::new(SessionRegistry::new()),
            Arc::new(TokioMutex::new(session_sender)),
            Arc::new(SessionConnector::new(tcp_connector, signer, clock.clone(), rng.clone(), SessionOption::default())),
            Arc::new(DialedPeers::new()),
            connecting_ids,
            node_profile_repo,
            clock.clone(),
            Arc::new(SleeperImpl),
            rng,
            NodeFinderOption {
                state_dir: state_dir.to_string(),
                max_connected_session_count: 3,
                max_accepted_session_count: 3,
                intervals: NodeFinderIntervals::default(),
            },
        )
        .await
    }

    fn node_profile(port: u16) -> NodeProfile {
        TestNodeProfile::random(vec![OmniAddr::create_tcp("127.0.0.1".parse().unwrap(), port)])
    }

    /// Counts the dials, and fails each one once the test opens the gate.
    struct CountingTcpConnector {
        count: Mutex<usize>,
        gate: Semaphore,
    }

    impl Default for CountingTcpConnector {
        fn default() -> Self {
            Self {
                count: Mutex::new(0),
                gate: Semaphore::new(0),
            }
        }
    }

    impl CountingTcpConnector {
        fn count(&self) -> usize {
            *self.count.lock()
        }
    }

    #[async_trait]
    impl ConnectionTcpConnector for CountingTcpConnector {
        async fn connect(&self, _addr: &OmniAddr) -> Result<TcpStream> {
            *self.count.lock() += 1;
            let _permit = self.gate.acquire().await.expect("the gate stays open");
            Err(Error::new(ErrorKind::NotConnected).with_message("counting connector does not connect"))
        }
    }
}
