use std::{collections::HashSet, sync::Arc};

use async_trait::async_trait;
use chrono::Utc;
use futures::future::join_all;
use parking_lot::Mutex;
use tokio::sync::{Mutex as TokioMutex, mpsc};

use omnius_core_base::{clock::Clock, sleeper::Sleeper};

use crate::{
    base::{
        lifecycle::Shutdown,
        sync::{FnHandle, FnHub},
    },
    core::session::{SessionAccepter, SessionConnector},
    model::{AssetKey, NodeProfile},
    prelude::*,
    protocol::{MessageCodec, NodeProfileCodec},
};

use super::*;

#[allow(dead_code)]
pub struct NodeFinder {
    my_node_profile: Arc<Mutex<NodeProfile>>,
    session_connector: Arc<SessionConnector>,
    session_accepter: Arc<SessionAccepter>,
    node_profile_repo: Arc<NodeFinderRepo>,
    node_profile_fetcher: Arc<dyn NodeProfileFetcher + Send + Sync>,
    clock: Arc<dyn Clock<Utc> + Send + Sync>,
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
        clock: Arc<dyn Clock<Utc> + Send + Sync>,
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
    pub async fn get_session_count(&self) -> usize {
        self.sessions.len().await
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
