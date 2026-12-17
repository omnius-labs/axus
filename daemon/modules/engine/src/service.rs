use std::path::Path;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

use tokio_util::bytes::Bytes;

use crate::{
    core::negotiator::PublicationView,
    engine::{Engine, EngineOption},
    generated::axus::file::MAX_BLOCK_LENGTH,
    model::{AppendContentResult, NodeProfile, Profile, ProfileDraft, ProfileId, Publication, PublicationRemoveResult, Subscription},
    prelude::*,
};

/// The previous entry point. It forwards to [`Engine`] until callers move to the feature services.
pub struct AxusService {
    engine: Engine,
}

pub type AxusServiceOption = EngineOption;

impl AxusService {
    pub async fn new<S: AsRef<Path>, A: AsRef<str>, T: AsRef<Path>>(state_dir: S, listen_addr: A, _temp_dir: T, option: AxusServiceOption) -> Result<Self> {
        Ok(AxusService {
            engine: Engine::start(state_dir, listen_addr, option).await?,
        })
    }

    pub async fn create_publication(&self, staging_dir: &std::path::Path, file_name: &str, size: i64) -> Result<Publication> {
        let file = self
            .engine
            .file_exchanger
            .file_publisher()
            .create_publication(staging_dir, file_name, size, MAX_BLOCK_LENGTH, None, 0)
            .await?;
        Ok(Publication::from_uncommitted(file))
    }

    pub async fn create_library_publication(&self, file_path: &str, file_name: &str, size: i64, modified_at: i64) -> Result<Publication> {
        let file = self
            .engine
            .file_exchanger
            .file_publisher()
            .import_library(file_path, file_name, size, modified_at, MAX_BLOCK_LENGTH)
            .await?;
        Ok(Publication::from_uncommitted(file))
    }

    pub async fn append_publication_content(&self, id: &str, offset: i64, bytes: Bytes) -> Result<AppendContentResult> {
        self.engine.file_exchanger.file_publisher().append_content(id, offset, bytes).await
    }

    pub async fn get_publication(&self, id: &str) -> Result<Option<Publication>> {
        let Some(view) = self.engine.file_exchanger.file_publisher().get_publication(id).await? else {
            return Ok(None);
        };
        Ok(Some(Self::publication_from_view(view)))
    }

    pub async fn list_publications(&self) -> Result<Vec<Publication>> {
        Ok(self
            .engine
            .file_exchanger
            .file_publisher()
            .list_publications()
            .await?
            .into_iter()
            .map(Self::publication_from_view)
            .collect())
    }

    pub async fn cancel_publication(&self, id: &str) -> Result<bool> {
        self.engine.file_exchanger.file_publisher().cancel_publication(id).await
    }

    pub async fn remove_publication(&self, id: &str) -> Result<PublicationRemoveResult> {
        self.engine.file_exchanger.file_publisher().remove_publication(id).await
    }

    fn publication_from_view(view: PublicationView) -> Publication {
        match view {
            PublicationView::Uncommitted(file) => Publication::from_uncommitted(file),
            PublicationView::Committed(record, _file) => {
                Publication::from_committed(record.publication_id, record.file_name, record.size, record.root_hash, record.created_at, record.updated_at)
            }
        }
    }

    pub async fn subscribe(&self, root_hash: &OmniHash, output_path: &str) -> Result<String> {
        self.engine.file_exchanger.file_subscriber().subscribe(root_hash, output_path, None, 0).await
    }

    pub async fn find_subscription(&self, id: &str) -> Result<Option<Subscription>> {
        Ok(self.engine.file_exchanger.file_subscriber().find_file(id).await?.map(Subscription::from))
    }

    pub async fn list_subscriptions(&self) -> Result<Vec<Subscription>> {
        Ok(self
            .engine
            .file_exchanger
            .file_subscriber()
            .list_files()
            .await?
            .into_iter()
            .map(Subscription::from)
            .collect())
    }

    pub async fn cancel_subscription(&self, id: &str) -> Result<()> {
        self.engine.file_exchanger.file_subscriber().cancel(id).await
    }

    pub async fn remove_subscription(&self, id: &str) -> Result<()> {
        self.engine.file_exchanger.file_subscriber().remove(id).await
    }

    pub async fn shutdown(&self) {
        self.engine.shutdown().await;
    }

    pub fn my_node_profile(&self) -> NodeProfile {
        self.engine.node_finder.my_node_profile()
    }

    pub async fn create_profile(&self, name: &str) -> Result<Profile> {
        let profile = self.engine.profile_store.create(name).await?;
        self.engine.profile_exchanger.refresh_provided().await?;
        Ok(profile)
    }

    pub async fn list_profiles(&self) -> Result<Vec<Profile>> {
        self.engine.profile_store.list().await
    }

    pub async fn get_profile(&self, id: &ProfileId) -> Result<Option<Profile>> {
        self.engine.profile_store.get(id).await
    }

    pub async fn active_profile(&self) -> Result<Option<Profile>> {
        self.engine.profile_store.active().await
    }

    pub async fn activate_profile(&self, id: &ProfileId) -> Result<()> {
        self.engine.profile_store.activate(id).await
    }

    pub async fn update_profile(&self, id: &ProfileId, draft: ProfileDraft) -> Result<Profile> {
        self.engine.profile_store.update(id, draft).await
    }

    pub async fn fetch_profile(&self, id: &ProfileId) -> Result<Profile> {
        self.engine.profile_exchanger.fetch(id).await
    }

    pub async fn stored_profile(&self, id: &ProfileId) -> Result<Option<Profile>> {
        self.engine.profile_exchanger.stored(id).await
    }
}

#[cfg(test)]
mod tests {
    use crate::protocol::MessageCodec;
    use std::{net::TcpListener, path::Path, sync::Arc, time::Duration};

    use chrono::Utc;
    use parking_lot::Mutex;
    use rand::{
        SeedableRng as _,
        rngs::{ChaCha20Rng, SysRng},
    };
    use rand_core::UnwrapErr;

    use testresult::TestResult;

    use omnius_core_base::clock::{Clock, ClockUtc};
    use omnius_core_omnikit::generated::omni_hash::{OmniHash, OmniHashAlgorithmType};
    use omnius_core_omnikit::model::omni_addr::OmniAddr;

    use crate::{
        base::connection::{ConnectionTcpConnectorImpl, TcpProxyOption, TcpProxyType},
        core::{
            identity::NodeIdentity,
            session::{
                SessionConnector,
                model::{SessionOption, SessionType},
            },
        },
        model::{AssetKey, NodeFinderIntervals, NodeProfile, Profile, ProfileDraft},
        prelude::*,
        test_support::{TEST_WATCHDOG, Watchdog},
    };

    use super::{AxusService, AxusServiceOption};

    #[tokio::test]
    async fn oversized_configuration_fails_before_starting_workers() -> TestResult {
        let dir = tempfile::tempdir()?;
        for option in [AxusServiceOption {
            advertise_addrs: vec![OmniAddr::new("a".repeat(513))],
            ..Default::default()
        }] {
            assert!(AxusService::new(dir.path(), "127.0.0.1:0", dir.path(), option).await.is_err());
        }
        assert!(!dir.path().join("identity").exists());
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn node_finds_asset_key_owner_through_bootstrap_node() -> TestResult {
        let dir = tempfile::tempdir()?;

        let owner = AxusService::new(dir.path().join("owner"), "127.0.0.1:0", dir.path(), fast_option(vec![])).await?;
        let owner_id = owner.engine.node_finder.my_node_profile().id().to_vec();

        let owner_node_profile = owner.engine.node_finder.my_node_profile();
        let seeker = AxusService::new(dir.path().join("seeker"), "127.0.0.1:0", dir.path(), fast_option(vec![owner_node_profile.clone()])).await?;

        // Kadex は自ノードより近いノードにだけ want を送るため、owner を最も近いノードにする
        let asset_key = AssetKey {
            typ: "test".to_string(),
            hash: OmniHash {
                typ: OmniHashAlgorithmType::Sha3_256,
                value: owner_id.clone(),
            },
        };
        let _push_handle = owner.engine.node_finder.listen_push_asset_keys({
            let asset_key = asset_key.clone();
            move |_| vec![asset_key.clone()]
        });
        let _want_handle = seeker.engine.node_finder.listen_want_asset_keys({
            let asset_key = asset_key.clone();
            move |_| vec![asset_key.clone()]
        });

        Watchdog::wait_for_with_snapshot(
            "the seeker finds the owner",
            || {
                let finder = seeker.engine.node_finder.clone();
                let asset_key = asset_key.clone();
                async move { !finder.find_node_profile(&asset_key).await.unwrap().is_empty() }
            },
            || {
                let finder = seeker.engine.node_finder.clone();
                async move { format!("sessions={}", finder.get_session_count().await) }
            },
        )
        .await?;
        let found = seeker.engine.node_finder.find_node_profile(&asset_key).await?;

        assert!(found.iter().all(|node_profile| node_profile.id() == owner_id.as_slice()));
        // owner は特定のアドレスで待ち受けているため、OS が割り当てた port を含むそのアドレスを広告する
        let owner_addr = owner_node_profile.addrs()[0].parse_tcp_ip()?;
        assert_eq!(owner_node_profile.addrs().len(), 1);
        assert_eq!(owner_addr.ip(), "127.0.0.1".parse::<std::net::IpAddr>()?);
        assert_ne!(owner_addr.port(), 0);
        assert!(found.iter().all(|node_profile| node_profile.addrs() == owner_node_profile.addrs()));
        assert_eq!(seeker.engine.node_finder.get_session_count().await, 1);
        assert_eq!(owner.engine.node_finder.get_session_count().await, 1);

        seeker.shutdown().await;
        owner.shutdown().await;

        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn nodes_dialing_each_other_keep_one_session() -> TestResult {
        // 同時に接続し合う状況は起動の時刻に左右されるため、何度か繰り返す
        for _ in 0..5 {
            let dir = tempfile::tempdir()?;
            let (a, b) = start_mutually_bootstrapped_pair(dir.path()).await?;

            Watchdog::wait_for_with_snapshot(
                "both nodes keep one Session",
                || {
                    let (a, b) = (a.engine.node_finder.clone(), b.engine.node_finder.clone());
                    async move { a.get_session_count().await == 1 && b.get_session_count().await == 1 }
                },
                || {
                    let (a, b) = (a.engine.node_finder.clone(), b.engine.node_finder.clone());
                    async move { format!("a={}, b={}", a.get_session_count().await, b.get_session_count().await) }
                },
            )
            .await?;

            // 重複した Session を閉じた後も、残した 1 本が閉じずに続くことを確かめる
            for _ in 0..10 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert_eq!(a.engine.node_finder.get_session_count().await, 1);
                assert_eq!(b.engine.node_finder.get_session_count().await, 1);
            }

            a.shutdown().await;
            b.shutdown().await;
        }

        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn node_finds_and_dials_an_owner_known_only_through_another_node() -> TestResult {
        let dir = tempfile::tempdir()?;

        // hub だけが owner と seeker の両方を知り、owner と seeker は hub だけを bootstrap に指定する
        let hub = AxusService::new(dir.path().join("hub"), "127.0.0.1:0", dir.path(), fast_option(vec![])).await?;
        let hub_node_profile = hub.engine.node_finder.my_node_profile();

        let owner = AxusService::new(dir.path().join("owner"), "127.0.0.1:0", dir.path(), fast_option(vec![hub_node_profile.clone()])).await?;
        let seeker = AxusService::new(dir.path().join("seeker"), "127.0.0.1:0", dir.path(), fast_option(vec![hub_node_profile.clone()])).await?;
        let owner_node_profile = owner.engine.node_finder.my_node_profile();

        // Kadex は自 node より AssetKey に近い node にだけ want と push を送るため、hub を最も近い node にする
        let asset_key = AssetKey {
            typ: "test".to_string(),
            hash: OmniHash {
                typ: OmniHashAlgorithmType::Sha3_256,
                value: hub_node_profile.id().to_vec(),
            },
        };
        let _push_handle = owner.engine.node_finder.listen_push_asset_keys({
            let asset_key = asset_key.clone();
            move |_| vec![asset_key.clone()]
        });
        let _want_handle = seeker.engine.node_finder.listen_want_asset_keys({
            let asset_key = asset_key.clone();
            move |_| vec![asset_key.clone()]
        });

        Watchdog::wait_for_with_snapshot(
            "the seeker finds the owner through the hub",
            || {
                let finder = seeker.engine.node_finder.clone();
                let asset_key = asset_key.clone();
                async move { !finder.find_node_profile(&asset_key).await.unwrap().is_empty() }
            },
            || {
                let finder = seeker.engine.node_finder.clone();
                async move { format!("sessions={}", finder.get_session_count().await) }
            },
        )
        .await?;
        let found = seeker.engine.node_finder.find_node_profile(&asset_key).await?;
        assert!(found.iter().all(|node_profile| **node_profile == owner_node_profile));

        // seeker と owner は hub から互いの NodeProfile を受け取り、広告されたアドレスで直接つながる
        Watchdog::wait_for_with_snapshot(
            "the seeker dials the owner and the hub",
            || {
                let finder = seeker.engine.node_finder.clone();
                async move { finder.get_session_count().await >= 2 }
            },
            || {
                let finder = seeker.engine.node_finder.clone();
                async move { format!("sessions={}", finder.get_session_count().await) }
            },
        )
        .await?;

        seeker.shutdown().await;
        owner.shutdown().await;
        hub.shutdown().await;

        Ok(())
    }

    #[tokio::test]
    async fn the_file_exchanger_use_is_accepted_after_startup() -> TestResult {
        let dir = tempfile::tempdir()?;
        let service = AxusService::new(dir.path().join("node"), "127.0.0.1:0", dir.path(), fast_option(vec![])).await?;
        let client_dir = tempfile::tempdir()?;
        let signer = crate::core::identity::NodeIdentity::load_or_create(client_dir.path()).await?.signer();
        let clock: Arc<dyn Clock<Utc> + Send + Sync> = Arc::new(ClockUtc);
        let connector = SessionConnector::new(
            Arc::new(
                ConnectionTcpConnectorImpl::new(TcpProxyOption {
                    typ: TcpProxyType::None,
                    addr: None,
                })
                .await?,
            ),
            signer,
            clock,
            Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng)))),
            SessionOption::default(),
        );
        let addr = service.engine.node_finder.my_node_profile().addrs()[0].clone();

        let session = tokio::time::timeout(TEST_WATCHDOG, connector.connect(&addr, &SessionType::FileExchanger))
            .await
            .expect("the FileExchanger use is accepted after startup")?;

        assert_eq!(session.typ, SessionType::FileExchanger);
        service.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn advertise_addrs_override_the_listen_address() -> TestResult {
        let dir = tempfile::tempdir()?;
        let advertise_addrs = vec![OmniAddr::create_tcp("203.0.113.1".parse()?, 6052)];
        let option = AxusServiceOption {
            advertise_addrs: advertise_addrs.clone(),
            ..fast_option(vec![])
        };

        let service = AxusService::new(dir.path().join("node"), "127.0.0.1:0", dir.path(), option).await?;
        assert_eq!(service.engine.node_finder.my_node_profile().addrs(), advertise_addrs);

        service.shutdown().await;

        Ok(())
    }

    #[tokio::test]
    async fn startup_truncates_advertised_addresses_to_the_wire_limit() -> TestResult {
        let dir = tempfile::tempdir()?;
        let addrs: Vec<_> = (0..12).map(|i| OmniAddr::create_tcp("127.0.0.1".parse().unwrap(), 1000 + i)).collect();
        let option = AxusServiceOption {
            advertise_addrs: addrs.clone(),
            ..fast_option(vec![])
        };
        let service = AxusService::new(dir.path().join("state"), "127.0.0.1:0", dir.path(), option).await?;
        let profile = service.engine.node_finder.my_node_profile();
        assert_eq!(profile.addrs(), &addrs[..NodeProfile::MAX_WIRE_ADDRS]);
        assert_eq!(crate::protocol::NodeProfileCodec::decode(&crate::protocol::NodeProfileCodec::encode(&profile)?)?, profile);
        service.shutdown().await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn profile_axus_service_lifecycle() -> TestResult {
        let dir = tempfile::tempdir()?;
        let state_dir = dir.path().join("node");
        let service = AxusService::new(&state_dir, "127.0.0.1:0", dir.path(), fast_option(vec![])).await?;
        let active = service.active_profile().await?.unwrap();
        assert_eq!(active.id().name(), "Anonymous");
        assert_eq!(active.version(), 1);

        let updated = service
            .update_profile(
                active.id(),
                ProfileDraft {
                    messages: vec![crate::generated::axus::model::ProfileMessage {
                        posted_time: Utc::now().timestamp(),
                        body: crate::generated::axus::model::ProfileMessageBody::Inline { value: b"hello".to_vec() },
                    }],
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(updated.version(), 2);
        service.shutdown().await;
        assert!(service.active_profile().await.is_err());
        drop(service);

        let service = AxusService::new(&state_dir, "127.0.0.1:0", dir.path(), fast_option(vec![])).await?;
        let active = service.active_profile().await?.unwrap();
        assert_eq!(active.id(), updated.id());
        assert_eq!(active.version(), 2);
        assert_eq!(active.messages().len(), 1);
        service.shutdown().await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn profile_exchanger_fetches_a_profile_between_services() -> TestResult {
        let dir = tempfile::tempdir()?;
        let owner = AxusService::new(dir.path().join("owner"), "127.0.0.1:0", dir.path(), fast_option(vec![])).await?;
        let owner_profile = owner.active_profile().await?.expect("a fresh node has an active profile");
        let seeker = AxusService::new(
            dir.path().join("seeker"),
            "127.0.0.1:0",
            dir.path(),
            fast_option(vec![owner.engine.node_finder.my_node_profile()]),
        )
        .await?;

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
                // 受理 worker の 1 秒の待機より、Hello の受信期限を長くする
                communicate: Duration::from_millis(500),
                lookup: Duration::from_millis(100),
            },
            ..Default::default()
        }
    }

    /// 互いを bootstrap に指定した 2 つの node を同時に起動する。
    /// 署名済みの NodeProfile に待ち受け port が入るため、起動の前に port を確定させる必要がある。
    /// port を確保してから bind するまでの間に他のテストが同じ port を使うことがあるため、その場合は port を取り直して起動をやり直す。
    async fn start_mutually_bootstrapped_pair(base_dir: &Path) -> Result<(AxusService, AxusService)> {
        const MAX_ATTEMPTS: usize = 3;

        let a_dir = base_dir.join("a");
        let b_dir = base_dir.join("b");
        // 鍵は永続化されるため、やり直しても公開鍵は変わらない
        let a_signer = NodeIdentity::load_or_create(&a_dir.join("identity")).await?.signer();
        let b_signer = NodeIdentity::load_or_create(&b_dir.join("identity")).await?.signer();

        let mut attempt = 1;
        loop {
            let (a_port, b_port) = (free_port()?, free_port()?);
            let a_node_profile = NodeProfile::sign(&a_signer, vec![OmniAddr::create_tcp("127.0.0.1".parse()?, a_port)], Utc::now())?;
            let b_node_profile = NodeProfile::sign(&b_signer, vec![OmniAddr::create_tcp("127.0.0.1".parse()?, b_port)], Utc::now())?;

            let (a, b) = tokio::join!(
                AxusService::new(&a_dir, format!("127.0.0.1:{a_port}"), base_dir, fast_option(vec![b_node_profile])),
                AxusService::new(&b_dir, format!("127.0.0.1:{b_port}"), base_dir, fast_option(vec![a_node_profile])),
            );
            let error = match (a, b) {
                (Ok(a), Ok(b)) => return Ok((a, b)),
                (Ok(started), Err(error)) | (Err(error), Ok(started)) => {
                    started.shutdown().await;
                    error
                }
                (Err(error), Err(_)) => error,
            };

            let is_addr_in_use = std::error::Error::source(&error)
                .and_then(|source| source.downcast_ref::<std::io::Error>())
                .is_some_and(|source| source.kind() == std::io::ErrorKind::AddrInUse);
            if !is_addr_in_use || attempt >= MAX_ATTEMPTS {
                return Err(error);
            }
            attempt += 1;
        }
    }

    fn free_port() -> Result<u16> {
        Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
    }
}
