use std::{path::Path, sync::Arc};

use parking_lot::Mutex;
use rand::{
    SeedableRng,
    rngs::{ChaCha20Rng, SysRng},
};
use rand_core::UnwrapErr;
use tokio_util::bytes::Bytes;

use omnius_core_base::{
    clock::{Clock, ClockUtc},
    sleeper::{Sleeper, SleeperImpl},
    tsid::TsidProviderImpl,
};
use omnius_core_omnikit::generated::omni_hash::OmniHash;
use omnius_core_omnikit::model::omni_addr::OmniAddr;

pub use crate::core::negotiator::node::node_finder::NodeFinderIntervals;
use crate::{
    base::{
        connection::tcp::{
            accepter::{ConnectionTcpAccepter, ConnectionTcpAccepterImpl},
            connector::{ConnectionTcpConnector, ConnectionTcpConnectorImpl, TcpProxyOption, TcpProxyType},
        },
        lifecycle::Shutdown,
    },
    core::{
        identity::NodeIdentity,
        negotiator::{
            file::{
                file_exchanger::{FileExchanger, FileExchangerOption},
                file_exchanger_intervals::FileExchangerIntervals,
                file_publisher::FilePublisher,
                file_subscriber::FileSubscriber,
                location_finder::NodeFinderLocationFinder,
            },
            node::{
                node_finder::{NodeFinder, NodeFinderOption},
                node_finder_repo::NodeFinderRepo,
                node_profile_fetcher::NodeProfileFetcherImpl,
            },
            profile::{
                location_finder::NodeFinderProfileLocationFinder,
                profile_exchanger::{ProfileExchanger, ProfileExchangerIntervals, ProfileExchangerOption},
                profile_store::ProfileStore,
            },
        },
        session::{
            accepter::SessionAccepter,
            connector::SessionConnector,
            model::{SessionOption, SessionType},
        },
    },
    generated::axus::file::MAX_BLOCK_LENGTH,
    model::{AppendContentResult, NodeProfile, Profile, ProfileDraft, ProfileId, PublishedFile, PublishedFileRemoveResult, SubscribedFile},
    prelude::*,
};

pub struct AxusService {
    node_finder: Arc<NodeFinder>,
    file_publisher: Arc<FilePublisher>,
    file_subscriber: Arc<FileSubscriber>,
    profile_store: Arc<ProfileStore>,
    profile_exchanger: Arc<ProfileExchanger>,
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

#[derive(Debug, Clone, Default)]
pub struct AxusServiceOption {
    pub bootstrap_node_profiles: Vec<NodeProfile>,
    pub node_finder_intervals: NodeFinderIntervals,
    /// 空なら、待ち受けアドレスから広告するアドレスを決める
    pub advertise_addrs: Vec<OmniAddr>,
    pub use_upnp: bool,
}

impl AxusService {
    pub async fn new<S: AsRef<Path>, A: AsRef<str>, T: AsRef<Path>>(state_dir: S, listen_addr: A, _temp_dir: T, option: AxusServiceOption) -> Result<Self> {
        let mut started = StartedComponents::default();
        let result = Self::start(state_dir.as_ref(), listen_addr.as_ref(), option, &mut started).await;
        if result.is_err() {
            started.shutdown().await;
        }
        result
    }

    /// Starts the components and records each one in `started`, so that the caller can stop them when a later one fails.
    async fn start(state_dir: &Path, listen_addr: &str, option: AxusServiceOption, started: &mut StartedComponents) -> Result<Self> {
        // 明示設定の違反は、接続 worker の開始前に返す。
        for profile in &option.bootstrap_node_profiles {
            profile.to_uri()?;
        }
        NodeProfile::validate_addr_byte_lengths(&option.advertise_addrs)?;
        let tcp_accepter = ConnectionTcpAccepterImpl::new(&OmniAddr::from_host_and_port_str(listen_addr)?, option.use_upnp).await?;
        let my_addrs = if option.advertise_addrs.is_empty() {
            tcp_accepter.get_advertised_addrs().await?
        } else {
            option.advertise_addrs.clone()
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
        let bootstrap_node_profiles: Vec<&NodeProfile> = option.bootstrap_node_profiles.iter().collect();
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
                    intervals: option.node_finder_intervals,
                },
            )
            .await?,
        ));

        // 他の node の設定 p2p.bootstrap_nodes に書けるよう、起動時の制約を適用した NodeProfile を記録する
        info!(node_profile = node_finder.my_node_profile().to_uri()?, "node profile");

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
            node_finder,
            file_publisher,
            file_subscriber,
            profile_store,
            profile_exchanger,
            started: std::mem::take(started),
        })
    }

    pub async fn create_published_file(&self, staging_dir: &std::path::Path, file_name: &str, size: i64) -> Result<PublishedFile> {
        let file = self.file_publisher.create_published_file(staging_dir, file_name, size, MAX_BLOCK_LENGTH, None, 0).await?;
        Ok(file.into())
    }

    pub async fn create_published_file_from_library(&self, file_path: &str, file_name: &str, size: i64, modified_at: i64) -> Result<PublishedFile> {
        let file = self.file_publisher.import_library(file_path, file_name, size, modified_at, MAX_BLOCK_LENGTH).await?;
        Ok(file.into())
    }

    pub async fn append_published_file_content(&self, id: &str, offset: i64, bytes: Bytes) -> Result<AppendContentResult> {
        self.file_publisher.append_content(id, offset, bytes).await
    }

    pub async fn get_published_file(&self, id: &str) -> Result<Option<PublishedFile>> {
        Ok(self.file_publisher.get_published_file(id).await?.map(PublishedFile::from))
    }

    pub async fn list_published_files(&self) -> Result<Vec<PublishedFile>> {
        Ok(self.file_publisher.list_published_files().await?.into_iter().map(PublishedFile::from).collect())
    }

    pub async fn cancel_published_file(&self, id: &str) -> Result<bool> {
        self.file_publisher.cancel_published_file(id).await
    }

    pub async fn remove_published_file(&self, id: &str) -> Result<PublishedFileRemoveResult> {
        self.file_publisher.remove_published_file(id).await
    }

    pub async fn create_subscribed_file(&self, root_hash: &OmniHash, output_path: &str) -> Result<String> {
        self.file_subscriber.subscribe(root_hash, output_path, None, 0).await
    }

    pub async fn get_subscribed_file(&self, id: &str) -> Result<Option<SubscribedFile>> {
        Ok(self.file_subscriber.find_file(id).await?.map(SubscribedFile::from))
    }

    pub async fn list_subscribed_files(&self) -> Result<Vec<SubscribedFile>> {
        Ok(self.file_subscriber.list_files().await?.into_iter().map(SubscribedFile::from).collect())
    }

    pub async fn cancel_subscribed_file(&self, id: &str) -> Result<()> {
        self.file_subscriber.cancel(id).await
    }

    pub async fn remove_subscribed_file(&self, id: &str) -> Result<()> {
        self.file_subscriber.remove(id).await
    }

    pub async fn shutdown(&self) {
        self.started.shutdown().await;
    }

    pub fn my_node_profile(&self) -> NodeProfile {
        self.node_finder.my_node_profile()
    }

    pub async fn create_profile(&self, name: &str) -> Result<Profile> {
        let profile = self.profile_store.create(name).await?;
        self.profile_exchanger.refresh_provided().await?;
        Ok(profile)
    }

    pub async fn list_profiles(&self) -> Result<Vec<Profile>> {
        self.profile_store.list().await
    }

    pub async fn get_profile(&self, id: &ProfileId) -> Result<Option<Profile>> {
        self.profile_store.get(id).await
    }

    pub async fn active_profile(&self) -> Result<Option<Profile>> {
        self.profile_store.active().await
    }

    pub async fn activate_profile(&self, id: &ProfileId) -> Result<()> {
        self.profile_store.activate(id).await
    }

    pub async fn update_profile(&self, id: &ProfileId, draft: ProfileDraft) -> Result<Profile> {
        self.profile_store.update(id, draft).await
    }

    pub async fn fetch_profile(&self, id: &ProfileId) -> Result<Profile> {
        self.profile_exchanger.fetch(id).await
    }

    pub async fn stored_profile(&self, id: &ProfileId) -> Result<Option<Profile>> {
        self.profile_exchanger.stored(id).await
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use parking_lot::Mutex;
    use testresult::TestResult;

    use omnius_core_omnikit::model::omni_addr::OmniAddr;

    use crate::{
        core::negotiator::node::node_finder::NodeFinderIntervals,
        model::{NodeProfile, Profile},
        protocol::{MessageCodec as _, node_profile::NodeProfileCodec},
        test_support::Watchdog,
    };

    use super::{AxusService, AxusServiceOption};

    // Concurrency: a rejected configuration must not leave workers running, so the test looks for the identity
    // directory, which startup creates before it starts them.
    #[tokio::test]
    async fn oversized_configuration_fails_before_starting_workers() -> TestResult {
        let dir = tempfile::tempdir()?;
        let option = AxusServiceOption {
            advertise_addrs: vec![OmniAddr::new("a".repeat(513))],
            ..Default::default()
        };
        assert!(AxusService::new(dir.path(), "127.0.0.1:0", dir.path(), option).await.is_err());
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
        assert!(AxusService::new(&state_dir, "127.0.0.1:0", dir.path(), fast_option(vec![])).await.is_err());
        assert!(state_dir.join("file_exchanger/file_publisher/blocks/LOCK").is_file());

        tokio::fs::remove_file(&subscriber_dir).await?;
        let service = AxusService::new(&state_dir, "127.0.0.1:0", dir.path(), fast_option(vec![])).await?;
        service.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn startup_advertises_the_configured_addresses_up_to_the_wire_limit() -> TestResult {
        let dir = tempfile::tempdir()?;
        let addrs: Vec<_> = (0..12).map(|i| OmniAddr::create_tcp("127.0.0.1".parse().unwrap(), 1000 + i)).collect();
        let option = AxusServiceOption {
            advertise_addrs: addrs.clone(),
            ..fast_option(vec![])
        };
        let service = AxusService::new(dir.path().join("state"), "127.0.0.1:0", dir.path(), option).await?;
        let profile = service.my_node_profile();
        assert_eq!(profile.addrs(), &addrs[..NodeProfile::MAX_WIRE_ADDRS]);
        assert_eq!(NodeProfileCodec::decode(&NodeProfileCodec::encode(&profile)?)?, profile);
        service.shutdown().await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn profile_exchanger_fetches_a_profile_between_services() -> TestResult {
        let dir = tempfile::tempdir()?;
        let owner = AxusService::new(dir.path().join("owner"), "127.0.0.1:0", dir.path(), fast_option(vec![])).await?;
        let owner_profile = owner.active_profile().await?.expect("a fresh node has an active profile");
        let seeker = AxusService::new(dir.path().join("seeker"), "127.0.0.1:0", dir.path(), fast_option(vec![owner.my_node_profile()])).await?;

        let fetched = Arc::new(Mutex::new(None::<Profile>));
        Watchdog::wait_for("the seeker fetches the owner's profile", || {
            let seeker = &seeker;
            let id = owner_profile.id();
            let fetched = fetched.clone();
            async move {
                match seeker.fetch_profile(id).await {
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
        assert_eq!(seeker.stored_profile(owner_profile.id()).await?, Some(owner_profile.clone()));

        let seeker_dir = dir.path().join("seeker");
        seeker.shutdown().await;
        drop(seeker);
        let reopened = AxusService::new(&seeker_dir, "127.0.0.1:0", dir.path(), fast_option(vec![])).await?;
        assert_eq!(reopened.stored_profile(owner_profile.id()).await?, Some(owner_profile.clone()));

        reopened.shutdown().await;
        owner.shutdown().await;
        Ok(())
    }

    fn fast_option(bootstrap_node_profiles: Vec<NodeProfile>) -> AxusServiceOption {
        AxusServiceOption {
            bootstrap_node_profiles,
            node_finder_intervals: NodeFinderIntervals {
                connect: Duration::from_millis(100),
                compute: Duration::from_millis(100),
                // The peer has three cycles to answer the handshake, which has to outlast the wait of its accept worker of one second.
                communicate: Duration::from_millis(500),
                lookup: Duration::from_millis(100),
            },
            ..Default::default()
        }
    }
}
