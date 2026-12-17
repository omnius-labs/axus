use std::{net::TcpListener, path::Path, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::Utc;
use parking_lot::Mutex;
use rand::{
    Rng as _,
    rngs::{ChaCha20Rng, SysRng},
};
use rand_core::UnwrapErr;
use testresult::TestResult;

use omnius_core_base::clock::{Clock, ClockUtc};
use omnius_core_omnikit::{
    generated::omni_hash::{OmniHash, OmniHashAlgorithmType},
    model::omni_addr::OmniAddr,
};

use crate::{
    base::{
        connection::{ConnectionTcpConnectorImpl, TcpProxyOption, TcpProxyType},
        runtime::Shutdown,
    },
    core::{
        identity::NodeIdentity,
        session::{
            SessionConnector,
            model::{SessionOption, SessionType},
        },
    },
    model::{AppendContentResult, AssetKey, NodeFinderIntervals, NodeProfile, Profile, ProfileDraft, PublicationStatus, SubscriptionStatus},
    protocol::MessageCodec,
    test_support::{TEST_WATCHDOG, Watchdog},
};

use super::*;

/// Helpers shared by the engine tests.
struct Harness;

impl Harness {
    fn failing_after(stage: StartupStage) -> EngineDependencies {
        EngineDependencies {
            fail_after: Some(stage),
            ..EngineDependencies::production()
        }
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

    /// 互いを bootstrap に指定した 2 つの node を同時に起動する。
    /// 署名済みの NodeProfile に待ち受け port が入るため、起動の前に port を確定させる必要がある。
    /// port を確保してから bind するまでの間に他のテストが同じ port を使うことがあるため、その場合は port を取り直して起動をやり直す。
    async fn start_mutually_bootstrapped_pair(base_dir: &Path) -> Result<(Engine, Engine)> {
        const MAX_ATTEMPTS: usize = 3;

        let a_dir = base_dir.join("a");
        let b_dir = base_dir.join("b");
        // 鍵は永続化されるため、やり直しても公開鍵は変わらない
        let a_signer = NodeIdentity::load_or_create(&a_dir.join("identity")).await?.signer();
        let b_signer = NodeIdentity::load_or_create(&b_dir.join("identity")).await?.signer();

        let mut attempt = 1;
        loop {
            let (a_port, b_port) = (Harness::free_port()?, Harness::free_port()?);
            let a_node_profile = NodeProfile::sign(&a_signer, vec![OmniAddr::create_tcp("127.0.0.1".parse()?, a_port)], Utc::now())?;
            let b_node_profile = NodeProfile::sign(&b_signer, vec![OmniAddr::create_tcp("127.0.0.1".parse()?, b_port)], Utc::now())?;

            let (a, b) = tokio::join!(
                Engine::start(&a_dir, format!("127.0.0.1:{a_port}"), Harness::fast_option(vec![b_node_profile])),
                Engine::start(&b_dir, format!("127.0.0.1:{b_port}"), Harness::fast_option(vec![a_node_profile])),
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

const ALL_STAGES: [StartupStage; 8] = [
    StartupStage::AuthStore,
    StartupStage::ProfileStore,
    StartupStage::Listener,
    StartupStage::NodeFinder,
    StartupStage::Publication,
    StartupStage::Subscription,
    StartupStage::FileExchanger,
    StartupStage::ProfileExchanger,
];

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
        let addr = format!("127.0.0.1:{}", Harness::free_port()?);

        let error = Engine::start_with(&state_dir, &addr, EngineOption::default(), Harness::failing_after(stage)).await;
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
    let port = Harness::free_port()?;
    let addr = format!("127.0.0.1:{port}");
    assert!(
        Engine::start_with(
            &dir.path().join("node"),
            &addr,
            EngineOption::default(),
            Harness::failing_after(StartupStage::FileExchanger)
        )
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
    let addr = format!("127.0.0.1:{}", Harness::free_port()?);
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
        [
            "profile_exchanger",
            "file_exchanger",
            "subscription",
            "publication",
            "node_finder",
            "session_accepter",
            "listener",
            "profile_store",
            "auth_store"
        ]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_engines_exchange_a_file_without_an_http_server() -> TestResult {
    let dir = tempfile::tempdir()?;
    let publisher = Engine::start(dir.path().join("publisher"), "127.0.0.1:0", Harness::fast_option(vec![])).await?;
    let subscriber = Engine::start(dir.path().join("subscriber"), "127.0.0.1:0", Harness::fast_option(vec![publisher.node().my_node_profile()])).await?;

    let content: Vec<u8> = (0..300_000_u32).map(|i| (i % 253) as u8).collect();
    let publication = publisher.publications().create_upload("shared.bin", content.len() as i64).await?;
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

    let subscribed = subscriber.subscriptions().subscribe(&root_hash, "shared.bin").await?;
    let output = dir.path().join("subscriber/downloads/shared.bin");
    assert_eq!(subscribed.output_name, "shared.bin");
    let id = subscribed.id;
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
    let owner = Engine::start(dir.path().join("owner"), "127.0.0.1:0", Harness::fast_option(vec![])).await?;
    let owner_profile = owner.profiles().active().await?.expect("a fresh node has an active profile");
    let seeker = Engine::start(dir.path().join("seeker"), "127.0.0.1:0", Harness::fast_option(vec![owner.node().my_node_profile()])).await?;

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
    let engine = Engine::start(dir.path().join("node"), "127.0.0.1:0", Harness::fast_option(vec![])).await?;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn node_finds_asset_key_owner_through_bootstrap_node() -> TestResult {
    let dir = tempfile::tempdir()?;

    let owner = Engine::start(dir.path().join("owner"), "127.0.0.1:0", Harness::fast_option(vec![])).await?;
    let owner_id = owner.node_finder.my_node_profile().id().to_vec();

    let owner_node_profile = owner.node_finder.my_node_profile();
    let seeker = Engine::start(dir.path().join("seeker"), "127.0.0.1:0", Harness::fast_option(vec![owner_node_profile.clone()])).await?;

    // Kadex は自ノードより近いノードにだけ want を送るため、owner を最も近いノードにする
    let asset_key = AssetKey {
        typ: "test".to_string(),
        hash: OmniHash {
            typ: OmniHashAlgorithmType::Sha3_256,
            value: owner_id.clone(),
        },
    };
    let _push_handle = owner.node_finder.listen_push_asset_keys({
        let asset_key = asset_key.clone();
        move |_| vec![asset_key.clone()]
    });
    let _want_handle = seeker.node_finder.listen_want_asset_keys({
        let asset_key = asset_key.clone();
        move |_| vec![asset_key.clone()]
    });

    Watchdog::wait_for_with_snapshot(
        "the seeker finds the owner",
        || {
            let finder = seeker.node_finder.clone();
            let asset_key = asset_key.clone();
            async move { !finder.find_node_profile(&asset_key).await.unwrap().is_empty() }
        },
        || {
            let finder = seeker.node_finder.clone();
            async move { format!("sessions={}", finder.get_session_count().await) }
        },
    )
    .await?;
    let found = seeker.node_finder.find_node_profile(&asset_key).await?;

    assert!(found.iter().all(|node_profile| node_profile.id() == owner_id.as_slice()));
    // owner は特定のアドレスで待ち受けているため、OS が割り当てた port を含むそのアドレスを広告する
    let owner_addr = owner_node_profile.addrs()[0].parse_tcp_ip()?;
    assert_eq!(owner_node_profile.addrs().len(), 1);
    assert_eq!(owner_addr.ip(), "127.0.0.1".parse::<std::net::IpAddr>()?);
    assert_ne!(owner_addr.port(), 0);
    assert!(found.iter().all(|node_profile| node_profile.addrs() == owner_node_profile.addrs()));
    assert_eq!(seeker.node_finder.get_session_count().await, 1);
    assert_eq!(owner.node_finder.get_session_count().await, 1);

    seeker.shutdown().await;
    owner.shutdown().await;

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nodes_dialing_each_other_keep_one_session() -> TestResult {
    // 同時に接続し合う状況は起動の時刻に左右されるため、何度か繰り返す
    for _ in 0..5 {
        let dir = tempfile::tempdir()?;
        let (a, b) = Harness::start_mutually_bootstrapped_pair(dir.path()).await?;

        Watchdog::wait_for_with_snapshot(
            "both nodes keep one Session",
            || {
                let (a, b) = (a.node_finder.clone(), b.node_finder.clone());
                async move { a.get_session_count().await == 1 && b.get_session_count().await == 1 }
            },
            || {
                let (a, b) = (a.node_finder.clone(), b.node_finder.clone());
                async move { format!("a={}, b={}", a.get_session_count().await, b.get_session_count().await) }
            },
        )
        .await?;

        // 重複した Session を閉じた後も、残した 1 本が閉じずに続くことを確かめる
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(a.node_finder.get_session_count().await, 1);
            assert_eq!(b.node_finder.get_session_count().await, 1);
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
    let hub = Engine::start(dir.path().join("hub"), "127.0.0.1:0", Harness::fast_option(vec![])).await?;
    let hub_node_profile = hub.node_finder.my_node_profile();

    let owner = Engine::start(dir.path().join("owner"), "127.0.0.1:0", Harness::fast_option(vec![hub_node_profile.clone()])).await?;
    let seeker = Engine::start(dir.path().join("seeker"), "127.0.0.1:0", Harness::fast_option(vec![hub_node_profile.clone()])).await?;
    let owner_node_profile = owner.node_finder.my_node_profile();

    // Kadex は自 node より AssetKey に近い node にだけ want と push を送るため、hub を最も近い node にする
    let asset_key = AssetKey {
        typ: "test".to_string(),
        hash: OmniHash {
            typ: OmniHashAlgorithmType::Sha3_256,
            value: hub_node_profile.id().to_vec(),
        },
    };
    let _push_handle = owner.node_finder.listen_push_asset_keys({
        let asset_key = asset_key.clone();
        move |_| vec![asset_key.clone()]
    });
    let _want_handle = seeker.node_finder.listen_want_asset_keys({
        let asset_key = asset_key.clone();
        move |_| vec![asset_key.clone()]
    });

    Watchdog::wait_for_with_snapshot(
        "the seeker finds the owner through the hub",
        || {
            let finder = seeker.node_finder.clone();
            let asset_key = asset_key.clone();
            async move { !finder.find_node_profile(&asset_key).await.unwrap().is_empty() }
        },
        || {
            let finder = seeker.node_finder.clone();
            async move { format!("sessions={}", finder.get_session_count().await) }
        },
    )
    .await?;
    let found = seeker.node_finder.find_node_profile(&asset_key).await?;
    assert!(found.iter().all(|node_profile| **node_profile == owner_node_profile));

    // seeker と owner は hub から互いの NodeProfile を受け取り、広告されたアドレスで直接つながる
    Watchdog::wait_for_with_snapshot(
        "the seeker dials the owner and the hub",
        || {
            let finder = seeker.node_finder.clone();
            async move { finder.get_session_count().await >= 2 }
        },
        || {
            let finder = seeker.node_finder.clone();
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
    let service = Engine::start(dir.path().join("node"), "127.0.0.1:0", Harness::fast_option(vec![])).await?;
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
    let addr = service.node_finder.my_node_profile().addrs()[0].clone();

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
    let option = EngineOption {
        advertise_addrs: advertise_addrs.clone(),
        ..Harness::fast_option(vec![])
    };

    let service = Engine::start(dir.path().join("node"), "127.0.0.1:0", option).await?;
    assert_eq!(service.node_finder.my_node_profile().addrs(), advertise_addrs);

    service.shutdown().await;

    Ok(())
}

#[tokio::test]
async fn startup_truncates_advertised_addresses_to_the_wire_limit() -> TestResult {
    let dir = tempfile::tempdir()?;
    let addrs: Vec<_> = (0..12).map(|i| OmniAddr::create_tcp("127.0.0.1".parse().unwrap(), 1000 + i)).collect();
    let option = EngineOption {
        advertise_addrs: addrs.clone(),
        ..Harness::fast_option(vec![])
    };
    let service = Engine::start(dir.path().join("state"), "127.0.0.1:0", option).await?;
    let profile = service.node_finder.my_node_profile();
    assert_eq!(profile.addrs(), &addrs[..NodeProfile::MAX_WIRE_ADDRS]);
    assert_eq!(crate::protocol::NodeProfileCodec::decode(&crate::protocol::NodeProfileCodec::encode(&profile)?)?, profile);
    service.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn profile_axus_service_lifecycle() -> TestResult {
    let dir = tempfile::tempdir()?;
    let state_dir = dir.path().join("node");
    let service = Engine::start(&state_dir, "127.0.0.1:0", Harness::fast_option(vec![])).await?;
    let active = service.profiles().active().await?.unwrap();
    assert_eq!(active.id().name(), "Anonymous");
    assert_eq!(active.version(), 1);

    let updated = service
        .profiles()
        .update(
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
    assert!(service.profiles().active().await.is_err());
    drop(service);

    let service = Engine::start(&state_dir, "127.0.0.1:0", Harness::fast_option(vec![])).await?;
    let active = service.profiles().active().await?.unwrap();
    assert_eq!(active.id(), updated.id());
    assert_eq!(active.version(), 2);
    assert_eq!(active.messages().len(), 1);
    service.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn profile_exchanger_fetches_a_profile_between_services() -> TestResult {
    let dir = tempfile::tempdir()?;
    let owner = Engine::start(dir.path().join("owner"), "127.0.0.1:0", Harness::fast_option(vec![])).await?;
    let owner_profile = owner.profiles().active().await?.expect("a fresh node has an active profile");
    let seeker = Engine::start(dir.path().join("seeker"), "127.0.0.1:0", Harness::fast_option(vec![owner.node_finder.my_node_profile()])).await?;

    let fetched = Arc::new(Mutex::new(None::<Profile>));
    Watchdog::wait_for("the seeker fetches the owner's profile", || {
        let seeker = &seeker;
        let id = owner_profile.id();
        let fetched = fetched.clone();
        async move {
            match seeker.profiles().fetch(id).await {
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
    assert_eq!(seeker.profiles().stored(owner_profile.id()).await?, Some(owner_profile.clone()));

    let seeker_dir = dir.path().join("seeker");
    seeker.shutdown().await;
    drop(seeker);
    let reopened = Engine::start(&seeker_dir, "127.0.0.1:0", Harness::fast_option(vec![])).await?;
    assert_eq!(reopened.profiles().stored(owner_profile.id()).await?, Some(owner_profile.clone()));

    reopened.shutdown().await;
    owner.shutdown().await;
    Ok(())
}
