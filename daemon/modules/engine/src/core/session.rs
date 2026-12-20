mod accepter;
mod connector;
pub mod message;
pub mod model;

pub use accepter::*;
pub use connector::*;

#[cfg(test)]
mod tests {
    use crate::protocol::session::*;
    use std::{
        net::{IpAddr, SocketAddr},
        sync::Arc,
        time::Duration,
    };

    use async_trait::async_trait;
    use parking_lot::Mutex;
    use rand::{
        SeedableRng as _,
        rngs::{ChaCha20Rng, SysRng},
    };
    use rand_core::UnwrapErr;
    use testresult::TestResult;
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::{TcpListener, TcpStream},
        sync::{Mutex as TokioMutex, Semaphore, mpsc},
    };
    use tokio_util::bytes::Bytes;

    use omnius_core_base::{clock::ClockUtc, sleeper::FakeSleeper};
    use omnius_core_omnikit::model::omni_addr::OmniAddr;
    use omnius_core_omnikit::{
        generated::{
            omni_secure::{AuthType, ProfileMessage},
            omni_sign::{OmniSignType, OmniSigner},
        },
        model::omni_secure::{CipherAlgorithmType, HashAlgorithmType, KeyDerivationAlgorithmType, KeyExchangeAlgorithmType},
        service::connection::secure::{OmniSecureStream, OmniSecureStreamType},
    };

    use crate::{
        base::{
            connection::{
                ConnectionTcpAccepter, ConnectionTcpAccepterImpl, ConnectionTcpConnector, ConnectionTcpConnectorImpl, FramedRecvExt as _, FramedSendExt as _, FramedStream,
                TcpProxyOption, TcpProxyType,
            },
            lifecycle::Shutdown,
        },
        core::session::{
            SessionAccepter, SessionConnector,
            message::{HelloMessage, SessionVersion, V1RequestMessage, V1RequestType, V1ResultMessage, V1ResultType},
            model::{SessionOption, SessionType},
        },
        prelude::*,
        test_support::TEST_WATCHDOG,
    };

    #[tokio::test]
    #[ignore]
    async fn simple_test() -> TestResult {
        let tcp_accepter = Arc::new(ConnectionTcpAccepterImpl::new(&OmniAddr::create_tcp("127.0.0.1".parse()?, 60000), false).await?);
        let tcp_connector = Arc::new(
            ConnectionTcpConnectorImpl::new(TcpProxyOption {
                typ: TcpProxyType::None,
                addr: None,
            })
            .await?,
        );

        let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?);
        let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
        let sleeper = Arc::new(FakeSleeper);

        let session_accepter = SessionAccepter::new(
            tcp_accepter.clone(),
            signer.clone(),
            Arc::new(ClockUtc),
            sleeper.clone(),
            rng.clone(),
            &[SessionType::NodeFinder],
            SessionOption::default(),
        )
        .await;
        let session_connector = SessionConnector::new(tcp_connector, signer, Arc::new(ClockUtc), rng, SessionOption::default());

        let client = Arc::new(
            session_connector
                .connect(&OmniAddr::create_tcp("127.0.0.1".parse()?, 60000), &SessionType::NodeFinder)
                .await?,
        );
        let server = Arc::new(session_accepter.accept(&SessionType::NodeFinder).await?);

        client
            .stream
            .sender
            .lock()
            .await
            .send_message(&TestMessage {
                value: "Hello, World!".to_string(),
            })
            .await?;
        let text: TestMessage = server.stream.receiver.lock().await.recv_message().await?;

        println!("{}", text.value);

        session_accepter.shutdown().await;
        tcp_accepter.shutdown().await;

        Ok(())
    }

    #[tokio::test]
    async fn unsupported_requests_do_not_stop_accept_tasks() -> TestResult {
        let (tcp_accepter, tcp_connector) = loopback_tcp_pair();
        let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?);
        let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
        let sleeper = Arc::new(FakeSleeper);
        let addr = OmniAddr::create_tcp("127.0.0.1".parse()?, 1);

        let session_accepter = SessionAccepter::new(
            tcp_accepter,
            signer.clone(),
            Arc::new(ClockUtc),
            sleeper,
            rng.clone(),
            &[SessionType::NodeFinder],
            SessionOption::default(),
        )
        .await;
        let session_connector = SessionConnector::new(tcp_connector.clone(), signer.clone(), Arc::new(ClockUtc), rng, SessionOption::default());

        for _ in 0..3 {
            match tokio::time::timeout(TEST_WATCHDOG, session_connector.connect(&addr, &SessionType::FileExchanger)).await? {
                Ok(_) => panic!("unsupported FileExchanger session was accepted"),
                Err(e) => assert_eq!(e.kind(), &ErrorKind::Reject),
            }
        }

        let result = tokio::time::timeout(TEST_WATCHDOG, request_session(tcp_connector.as_ref(), signer.as_ref(), &addr, V1RequestType::Unknown)).await??;
        assert_eq!(result, V1ResultType::Reject);

        let client = tokio::time::timeout(TEST_WATCHDOG, session_connector.connect(&addr, &SessionType::NodeFinder)).await??;
        let server = tokio::time::timeout(TEST_WATCHDOG, session_accepter.accept(&SessionType::NodeFinder)).await??;
        assert_eq!(client.typ, SessionType::NodeFinder);
        assert_eq!(server.typ, SessionType::NodeFinder);

        session_accepter.shutdown().await;

        Ok(())
    }

    #[tokio::test]
    async fn enabled_profile_exchanger_session_is_routed() -> TestResult {
        let (tcp_accepter, tcp_connector) = loopback_tcp_pair();
        let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?);
        let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
        let sleeper = Arc::new(FakeSleeper);
        let addr = OmniAddr::create_tcp("127.0.0.1".parse()?, 1);

        let session_accepter = SessionAccepter::new(
            tcp_accepter,
            signer.clone(),
            Arc::new(ClockUtc),
            sleeper,
            rng.clone(),
            &[SessionType::NodeFinder, SessionType::ProfileExchanger],
            SessionOption::default(),
        )
        .await;
        let session_connector = SessionConnector::new(tcp_connector, signer, Arc::new(ClockUtc), rng, SessionOption::default());

        let client = tokio::time::timeout(TEST_WATCHDOG, session_connector.connect(&addr, &SessionType::ProfileExchanger)).await??;
        let server = tokio::time::timeout(TEST_WATCHDOG, session_accepter.accept(&SessionType::ProfileExchanger)).await??;
        assert_eq!(client.typ, SessionType::ProfileExchanger);
        assert_eq!(server.typ, SessionType::ProfileExchanger);
        assert_eq!(SessionType::ProfileExchanger.max_frame_length(), crate::protocol::profile::MAX_FRAME_LENGTH);

        session_accepter.shutdown().await;

        Ok(())
    }

    #[tokio::test]
    async fn the_profile_exchanger_accept_limit_counts_queued_sessions() -> TestResult {
        let (tcp_accepter, tcp_connector) = loopback_tcp_pair();
        let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?);
        let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
        let sleeper = Arc::new(FakeSleeper);
        let addr = OmniAddr::create_tcp("127.0.0.1".parse()?, 1);
        let limit = Arc::new(Semaphore::new(1));

        let session_accepter = SessionAccepter::new_with_limits(
            tcp_accepter,
            signer.clone(),
            Arc::new(ClockUtc),
            sleeper,
            rng.clone(),
            &[SessionType::ProfileExchanger],
            SessionOption::default(),
            &[(SessionType::ProfileExchanger, limit.clone())],
        )
        .await;
        let session_connector = SessionConnector::new(tcp_connector, signer, Arc::new(ClockUtc), rng, SessionOption::default());

        let first = tokio::time::timeout(TEST_WATCHDOG, session_connector.connect(&addr, &SessionType::ProfileExchanger)).await??;
        let second = tokio::time::timeout(Duration::from_millis(200), session_connector.connect(&addr, &SessionType::ProfileExchanger)).await;
        assert!(second.is_err(), "a session waiting in the queue still holds the limit");

        let accepted = tokio::time::timeout(TEST_WATCHDOG, session_accepter.accept(&SessionType::ProfileExchanger)).await??;
        assert_eq!(accepted.typ, SessionType::ProfileExchanger);
        drop(accepted);
        drop(first);

        session_accepter.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn enabled_file_exchanger_session_is_routed() -> TestResult {
        let (tcp_accepter, tcp_connector) = loopback_tcp_pair();
        let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?);
        let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
        let sleeper = Arc::new(FakeSleeper);
        let addr = OmniAddr::create_tcp("127.0.0.1".parse()?, 1);

        let session_accepter = SessionAccepter::new(
            tcp_accepter,
            signer.clone(),
            Arc::new(ClockUtc),
            sleeper,
            rng.clone(),
            &[SessionType::NodeFinder, SessionType::FileExchanger, SessionType::FileExchanger],
            SessionOption::default(),
        )
        .await;
        let session_connector = SessionConnector::new(tcp_connector, signer, Arc::new(ClockUtc), rng, SessionOption::default());

        let client = tokio::time::timeout(TEST_WATCHDOG, session_connector.connect(&addr, &SessionType::FileExchanger)).await??;
        let server = tokio::time::timeout(TEST_WATCHDOG, session_accepter.accept(&SessionType::FileExchanger)).await??;
        assert_eq!(client.typ, SessionType::FileExchanger);
        assert_eq!(server.typ, SessionType::FileExchanger);

        session_accepter.shutdown().await;

        Ok(())
    }

    #[tokio::test]
    async fn responsive_handshake_progresses_while_other_connections_are_silent() -> TestResult {
        let (accepter, connector, tcp_connector) = create_sessions(SessionOption::default(), &[SessionType::NodeFinder]).await?;
        let silent = open_silent_connections(&tcp_connector, 63).await?;

        let client = tokio::time::timeout(Duration::from_millis(500), connector.connect(&test_addr(), &SessionType::NodeFinder)).await??;
        let server = tokio::time::timeout(TEST_WATCHDOG, accepter.accept(&SessionType::NodeFinder)).await??;
        assert_eq!(client.typ, server.typ);

        accepter.shutdown().await;
        drop(silent);
        Ok(())
    }

    #[tokio::test]
    async fn pending_handshake_limit_rejects_the_65th_connection_and_recovers_after_timeout() -> TestResult {
        let option = SessionOption {
            handshake_timeout: Duration::from_secs(1),
            ..SessionOption::default()
        };
        let (accepter, connector, tcp_connector) = create_sessions(option, &[SessionType::NodeFinder]).await?;
        let silent = open_silent_connections(&tcp_connector, 64).await?;

        // 上限を超えた接続には secure handshake の message も送らない
        let excess = framed_stream(tcp_connector.connect(&test_addr()).await?);
        assert_eq!(
            tokio::time::timeout(Duration::from_millis(300), excess.receiver.lock().await.recv())
                .await?
                .unwrap_err()
                .kind(),
            &omnius_core_omnikit::ErrorKind::EndOfStream
        );

        tokio::time::timeout(TEST_WATCHDOG, async {
            for stream in &silent {
                assert!(stream.receiver.lock().await.recv().await.is_err());
            }
        })
        .await?;

        let client = tokio::time::timeout(TEST_WATCHDOG, connector.connect(&test_addr(), &SessionType::NodeFinder)).await??;
        let server = tokio::time::timeout(TEST_WATCHDOG, accepter.accept(&SessionType::NodeFinder)).await??;
        assert_eq!(client.typ, server.typ);
        accepter.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn connector_times_out_and_closes_an_unresponsive_connection() -> TestResult {
        let (tcp_accepter, tcp_connector) = loopback_tcp_pair();
        let connector = create_connector(
            tcp_connector,
            SessionOption {
                handshake_timeout: Duration::from_millis(50),
                ..SessionOption::default()
            },
        )?;
        let addr = test_addr();
        let (result, peer) = tokio::time::timeout(Duration::from_millis(500), async {
            tokio::join!(connector.connect(&addr, &SessionType::NodeFinder), tcp_accepter.accept())
        })
        .await?;
        assert_eq!(result.err().expect("handshake did not time out").kind(), &ErrorKind::NetworkError);
        let (peer, _) = peer?;
        let peer = framed_stream(peer);
        let _: ProfileMessage = peer.receiver.lock().await.recv_message().await?;
        assert!(
            tokio::time::timeout(Duration::from_millis(300), peer.receiver.lock().await.recv())
                .await
                .expect("connection remained open")
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn accepter_uses_one_deadline_across_handshake_steps() -> TestResult {
        let option = SessionOption {
            handshake_timeout: Duration::from_millis(400),
            ..SessionOption::default()
        };
        let (accepter, _connector, tcp_connector) = create_sessions(option, &[SessionType::NodeFinder]).await?;
        let peer = tcp_connector.connect(&test_addr()).await?;
        // secure handshake の待機に使った時間も全体の期限に含める。
        tokio::time::sleep(Duration::from_millis(250)).await;
        let peer = secure_framed_stream(peer, OmniSecureStreamType::Connected).await?;
        let _: HelloMessage = peer.receiver.lock().await.recv_message_with::<HelloMessageCodec>().await?;
        peer.sender
            .lock()
            .await
            .send_message_with::<HelloMessageCodec>(&HelloMessage { version: SessionVersion::V1 })
            .await?;
        // 用途の要求を待つ間も、TCP 受理時からの同じ期限で閉じる。
        assert!(
            tokio::time::timeout(Duration::from_millis(300), peer.receiver.lock().await.recv())
                .await
                .expect("connection remained open")
                .is_err()
        );
        accepter.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn connector_uses_one_deadline_across_handshake_steps() -> TestResult {
        let (tcp_accepter, tcp_connector) = loopback_tcp_pair();
        let connector = create_connector(
            tcp_connector,
            SessionOption {
                handshake_timeout: Duration::from_millis(400),
                ..SessionOption::default()
            },
        )?;
        let addr = test_addr();
        let connect = connector.connect(&addr, &SessionType::NodeFinder);
        let peer = async {
            let (peer, _) = tcp_accepter.accept().await?;
            // secure handshake の応答を遅らせ、残りの期限で用途選択を待たせる。
            tokio::time::sleep(Duration::from_millis(250)).await;
            let peer = secure_framed_stream(peer, OmniSecureStreamType::Accepted).await?;
            let _: HelloMessage = peer.receiver.lock().await.recv_message_with::<HelloMessageCodec>().await?;
            peer.sender
                .lock()
                .await
                .send_message_with::<HelloMessageCodec>(&HelloMessage { version: SessionVersion::V1 })
                .await?;
            let _: V1RequestMessage = peer.receiver.lock().await.recv_message_with::<V1RequestMessageCodec>().await?;
            assert!(
                tokio::time::timeout(Duration::from_millis(300), peer.receiver.lock().await.recv())
                    .await
                    .expect("connection remained open")
                    .is_err()
            );
            Result::Ok(())
        };
        let (result, peer_result) = tokio::time::timeout(Duration::from_millis(600), async { tokio::join!(connect, peer) }).await?;
        assert_eq!(result.err().expect("handshake did not time out").kind(), &ErrorKind::NetworkError);
        peer_result?;
        Ok(())
    }

    #[tokio::test]
    async fn connector_rejects_an_unknown_use_selection_result() -> TestResult {
        let (tcp_accepter, tcp_connector) = loopback_tcp_pair();
        let connector = create_connector(tcp_connector, SessionOption::default())?;
        let addr = test_addr();
        let connect = connector.connect(&addr, &SessionType::NodeFinder);
        let peer = async {
            let (peer, _) = tcp_accepter.accept().await?;
            let peer = secure_framed_stream(peer, OmniSecureStreamType::Accepted).await?;
            let _: HelloMessage = peer.receiver.lock().await.recv_message_with::<HelloMessageCodec>().await?;
            peer.sender
                .lock()
                .await
                .send_message_with::<HelloMessageCodec>(&HelloMessage { version: SessionVersion::V1 })
                .await?;
            let _: V1RequestMessage = peer.receiver.lock().await.recv_message_with::<V1RequestMessageCodec>().await?;
            peer.sender
                .lock()
                .await
                .send_message_with::<V1ResultMessageCodec>(&V1ResultMessage {
                    result_type: V1ResultType::Unknown,
                })
                .await?;
            Result::Ok(())
        };
        let (result, peer_result) = tokio::time::timeout(TEST_WATCHDOG, async { tokio::join!(connect, peer) }).await?;
        assert!(result.is_err());
        peer_result?;
        Ok(())
    }

    #[tokio::test]
    async fn unaccepted_session_is_dropped_after_the_wait_time() -> TestResult {
        let option = SessionOption {
            handshake_timeout: Duration::from_millis(300),
            ..SessionOption::default()
        };
        let (accepter, connector, _) = create_sessions(option, &[SessionType::FileExchanger]).await?;
        let addr = test_addr();

        let stale = tokio::time::timeout(TEST_WATCHDOG, connector.connect(&addr, &SessionType::FileExchanger)).await??;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let fresh = tokio::time::timeout(TEST_WATCHDOG, connector.connect(&addr, &SessionType::FileExchanger)).await??;

        // The stale Session is skipped, and the accepted one is the later connection.
        let accepted = tokio::time::timeout(TEST_WATCHDOG, accepter.accept(&SessionType::FileExchanger)).await??;
        fresh
            .stream
            .sender
            .lock()
            .await
            .send_message_with::<HelloMessageCodec>(&HelloMessage { version: SessionVersion::V1 })
            .await?;
        let _: HelloMessage = accepted.stream.receiver.lock().await.recv_message_with::<HelloMessageCodec>().await?;
        assert!(tokio::time::timeout(TEST_WATCHDOG, stale.stream.receiver.lock().await.recv()).await?.is_err());

        accepter.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn waiting_to_accept_one_use_does_not_block_accepting_another() -> TestResult {
        let (accepter, connector, _) = create_sessions(SessionOption::default(), &[SessionType::NodeFinder, SessionType::FileExchanger]).await?;
        let accepter = Arc::new(accepter);
        let addr = test_addr();

        // Nobody connects for this use, so the accept keeps waiting.
        let waiting = tokio::spawn({
            let accepter = accepter.clone();
            async move { accepter.accept(&SessionType::FileExchanger).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;

        let client = tokio::time::timeout(TEST_WATCHDOG, connector.connect(&addr, &SessionType::NodeFinder)).await??;
        let server = tokio::time::timeout(TEST_WATCHDOG, accepter.accept(&SessionType::NodeFinder)).await??;
        assert_eq!(client.typ, SessionType::NodeFinder);
        assert_eq!(server.typ, SessionType::NodeFinder);
        assert!(!waiting.is_finished());

        waiting.abort();
        accepter.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn handshake_deadline_starts_after_tcp_connect() -> TestResult {
        let (accepter, _connector, tcp_connector) = create_sessions(SessionOption::default(), &[SessionType::NodeFinder]).await?;
        let connector = create_connector(
            Arc::new(DelayedTcpConnector {
                inner: tcp_connector,
                delay: Duration::from_millis(100),
            }),
            SessionOption {
                handshake_timeout: Duration::from_millis(50),
                ..SessionOption::default()
            },
        )?;
        let client = tokio::time::timeout(TEST_WATCHDOG, connector.connect(&test_addr(), &SessionType::NodeFinder)).await??;
        let server = tokio::time::timeout(TEST_WATCHDOG, accepter.accept(&SessionType::NodeFinder)).await??;
        assert_eq!(client.typ, server.typ);
        accepter.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn accepter_accepts_the_handshake_frame_boundary_and_closes_an_oversized_frame() -> TestResult {
        let (accepter, _connector, tcp_connector) = create_sessions(SessionOption::default(), &[SessionType::NodeFinder]).await?;
        let peer = secure_framed_stream(tcp_connector.connect(&test_addr()).await?, OmniSecureStreamType::Connected).await?;
        let _: HelloMessage = peer.receiver.lock().await.recv_message_with::<HelloMessageCodec>().await?;
        peer.sender.lock().await.send(padded_hello_frame(SessionOption::HANDSHAKE_MAX_FRAME_LENGTH)?).await?;
        peer.sender
            .lock()
            .await
            .send_message_with::<V1RequestMessageCodec>(&V1RequestMessage {
                request_type: V1RequestType::NodeFinder,
            })
            .await?;
        let result: V1ResultMessage = tokio::time::timeout(TEST_WATCHDOG, peer.receiver.lock().await.recv_message_with::<V1ResultMessageCodec>()).await??;
        assert_eq!(result.result_type, V1ResultType::Accept);
        let _session = tokio::time::timeout(TEST_WATCHDOG, accepter.accept(&SessionType::NodeFinder)).await??;
        drop(peer);

        let peer = secure_framed_stream(tcp_connector.connect(&test_addr()).await?, OmniSecureStreamType::Connected).await?;
        let _: HelloMessage = peer.receiver.lock().await.recv_message_with::<HelloMessageCodec>().await?;
        peer.sender.lock().await.send(padded_hello_frame(SessionOption::HANDSHAKE_MAX_FRAME_LENGTH + 1)?).await?;
        assert!(
            tokio::time::timeout(Duration::from_millis(300), peer.receiver.lock().await.recv())
                .await
                .expect("connection remained open")
                .is_err()
        );
        accepter.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn connector_accepts_the_handshake_frame_boundary_and_closes_an_oversized_frame() -> TestResult {
        for length in [SessionOption::HANDSHAKE_MAX_FRAME_LENGTH, SessionOption::HANDSHAKE_MAX_FRAME_LENGTH + 1] {
            let (tcp_accepter, tcp_connector) = loopback_tcp_pair();
            let connector = create_connector(
                tcp_connector,
                SessionOption {
                    handshake_timeout: Duration::from_millis(100),
                    ..SessionOption::default()
                },
            )?;
            let addr = test_addr();
            let peer = async {
                let (peer, _) = tcp_accepter.accept().await?;
                let peer = secure_framed_stream(peer, OmniSecureStreamType::Accepted).await?;
                let _: HelloMessage = peer.receiver.lock().await.recv_message_with::<HelloMessageCodec>().await?;
                peer.sender.lock().await.send(padded_hello_frame(length)?).await?;
                if length == SessionOption::HANDSHAKE_MAX_FRAME_LENGTH {
                    let _: V1RequestMessage = peer.receiver.lock().await.recv_message_with::<V1RequestMessageCodec>().await?;
                    peer.sender
                        .lock()
                        .await
                        .send_message_with::<V1ResultMessageCodec>(&V1ResultMessage {
                            result_type: V1ResultType::Accept,
                        })
                        .await?;
                } else {
                    assert!(
                        tokio::time::timeout(Duration::from_millis(300), peer.receiver.lock().await.recv())
                            .await
                            .expect("connection remained open")
                            .is_err()
                    );
                }
                Result::Ok(())
            };
            let (result, peer_result) = tokio::time::timeout(TEST_WATCHDOG, async { tokio::join!(connector.connect(&addr, &SessionType::NodeFinder), peer) }).await?;
            peer_result?;
            if length == SessionOption::HANDSHAKE_MAX_FRAME_LENGTH {
                assert!(result.is_ok());
            } else {
                assert!(result.is_err());
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn established_sessions_use_the_frame_limit_for_their_purpose() -> TestResult {
        let (accepter, connector, _) = create_sessions(SessionOption::default(), &[SessionType::NodeFinder, SessionType::FileExchanger]).await?;
        for typ in [SessionType::NodeFinder, SessionType::FileExchanger] {
            let client = tokio::time::timeout(TEST_WATCHDOG, connector.connect(&test_addr(), &typ)).await??;
            let server = tokio::time::timeout(TEST_WATCHDOG, accepter.accept(&typ)).await??;
            let length = typ.max_frame_length();
            let frame = Bytes::from(vec![0; length]);
            let (sent, received) = tokio::time::timeout(TEST_WATCHDOG, async {
                tokio::join!(async { client.stream.sender.lock().await.send(frame.clone()).await }, async {
                    server.stream.receiver.lock().await.recv().await
                })
            })
            .await?;
            sent?;
            assert_eq!(received?, frame);
            let (sent, received) = tokio::time::timeout(TEST_WATCHDOG, async {
                tokio::join!(async { server.stream.sender.lock().await.send(frame.clone()).await }, async {
                    client.stream.receiver.lock().await.recv().await
                })
            })
            .await?;
            sent?;
            assert_eq!(received?, frame);
            let oversized = Bytes::from(vec![0; typ.max_frame_length() + 1]);
            assert!(client.stream.sender.lock().await.send(oversized.clone()).await.is_err());
            assert!(server.stream.sender.lock().await.send(oversized).await.is_err());
        }
        accepter.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_cancels_and_joins_pending_handshakes_without_waiting_for_the_deadline() -> TestResult {
        let option = SessionOption {
            handshake_timeout: Duration::from_secs(3600),
            ..SessionOption::default()
        };
        let (accepter, _connector, tcp_connector) = create_sessions(option, &[SessionType::NodeFinder]).await?;
        let silent = open_silent_connections(&tcp_connector, 8).await?;
        tokio::time::timeout(Duration::from_millis(300), accepter.shutdown()).await?;
        for peer in silent {
            assert!(
                tokio::time::timeout(Duration::from_millis(300), peer.receiver.lock().await.recv())
                    .await
                    .expect("connection remained open")
                    .is_err()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn established_session_does_not_expose_plaintext() -> TestResult {
        let (tcp_accepter, upstream_connector) = loopback_tcp_pair();
        let server_signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "server")?);
        let client_signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "client")?);
        let clock = Arc::new(ClockUtc);
        let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
        let accepter = SessionAccepter::new(
            tcp_accepter,
            server_signer.clone(),
            clock.clone(),
            Arc::new(FakeSleeper),
            rng.clone(),
            &[SessionType::NodeFinder],
            SessionOption::default(),
        )
        .await;
        let tcp_connector = Arc::new(
            ConnectionTcpConnectorImpl::new(TcpProxyOption {
                typ: TcpProxyType::None,
                addr: None,
            })
            .await?,
        );
        let connector = SessionConnector::new(tcp_connector, client_signer.clone(), clock, rng, SessionOption::default());

        // TCP を中継し、両方向それぞれの実際の byte 列を順序どおり記録する。
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let client_to_server = Arc::new(Mutex::new(Vec::new()));
        let server_to_client = Arc::new(Mutex::new(Vec::new()));
        let relay = tokio::spawn({
            let client_to_server = client_to_server.clone();
            let server_to_client = server_to_client.clone();
            async move {
                let (downstream, _) = listener.accept().await?;
                let upstream = upstream_connector.connect(&test_addr()).await?;
                downstream.set_nodelay(true)?;
                let (down_reader, down_writer) = downstream.into_split();
                let (up_reader, up_writer) = upstream.into_split();
                tokio::try_join!(
                    record_tcp_bytes(down_reader, up_writer, client_to_server),
                    record_tcp_bytes(up_reader, down_writer, server_to_client)
                )?;
                Result::Ok(())
            }
        });
        let client = tokio::time::timeout(TEST_WATCHDOG, connector.connect(&OmniAddr::create_tcp(addr.ip(), addr.port()), &SessionType::NodeFinder)).await??;
        let server = tokio::time::timeout(TEST_WATCHDOG, accepter.accept(&SessionType::NodeFinder)).await??;
        assert_eq!(client.cert.public_key, server_signer.sign(b"expected peer")?.public_key);
        assert_eq!(server.cert.public_key, client_signer.sign(b"expected peer")?.public_key);
        client_to_server.lock().clear();
        server_to_client.lock().clear();

        for (sender, receiver, recorded, direction) in [
            (&client.stream, &server.stream, &client_to_server, "connected"),
            (&server.stream, &client.stream, &server_to_client, "accepted"),
        ] {
            // secure stream の 64 KiB 境界もまたぐ message を送る。
            let plaintext = format!("Axus secret payload {direction} / 57e807fe-c5b4-4739-bb66-3427eccf87a5 / ");
            let message = TestMessage { value: plaintext.repeat(1024) };
            let encoded = message.export()?;
            let (sent, received) = tokio::time::timeout(TEST_WATCHDOG, async {
                tokio::join!(async { sender.sender.lock().await.send_message(&message).await }, async {
                    receiver.receiver.lock().await.recv_message::<TestMessage>().await
                })
            })
            .await?;
            sent?;
            assert_eq!(received?, message);
            let bytes = recorded.lock();
            assert!(bytes.len() > encoded.len(), "TCP capture must contain the transmitted message");
            assert!(!bytes.windows(encoded.len()).any(|window| window == encoded), "encoded plaintext appeared on TCP");
            assert!(!bytes.windows(plaintext.len()).any(|window| window == plaintext.as_bytes()), "message text appeared on TCP");
        }

        drop(client);
        drop(server);
        accepter.shutdown().await;
        tokio::time::timeout(TEST_WATCHDOG, relay).await???;
        Ok(())
    }

    async fn record_tcp_bytes(mut reader: tokio::net::tcp::OwnedReadHalf, mut writer: tokio::net::tcp::OwnedWriteHalf, recorded: Arc<Mutex<Vec<u8>>>) -> std::io::Result<()> {
        let mut buffer = [0; 8192];
        loop {
            let length = reader.read(&mut buffer).await?;
            if length == 0 {
                return writer.shutdown().await;
            }
            recorded.lock().extend_from_slice(&buffer[..length]);
            writer.write_all(&buffer[..length]).await?;
        }
    }

    async fn create_sessions(option: SessionOption, supported_types: &[SessionType]) -> Result<(SessionAccepter, SessionConnector, Arc<LoopbackTcpConnector>)> {
        let (tcp_accepter, tcp_connector) = loopback_tcp_pair();
        let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?);
        let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
        let accepter = SessionAccepter::new(tcp_accepter, signer, Arc::new(ClockUtc), Arc::new(FakeSleeper), rng, supported_types, option.clone()).await;
        let connector = create_connector(tcp_connector.clone(), option)?;
        Ok((accepter, connector, tcp_connector))
    }

    fn create_connector(tcp_connector: Arc<dyn ConnectionTcpConnector + Send + Sync>, option: SessionOption) -> Result<SessionConnector> {
        let signer = Arc::new(OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?);
        let rng = Arc::new(Mutex::new(ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng))));
        Ok(SessionConnector::new(tcp_connector, signer, Arc::new(ClockUtc), rng, option))
    }

    async fn open_silent_connections(tcp_connector: &LoopbackTcpConnector, count: usize) -> Result<Vec<FramedStream>> {
        let mut streams = Vec::new();
        for _ in 0..count {
            let stream = framed_stream(tcp_connector.connect(&test_addr()).await?);
            stream
                .sender
                .lock()
                .await
                .send_message(&ProfileMessage {
                    session_id: vec![1; 32],
                    auth_type: AuthType::Sign,
                    key_exchange_algorithm_type_flags: KeyExchangeAlgorithmType::X25519 as u32,
                    key_derivation_algorithm_type_flags: KeyDerivationAlgorithmType::HKDF as u32,
                    cipher_algorithm_type_flags: CipherAlgorithmType::AES_256_GCM as u32,
                    hash_algorithm_type_flags: HashAlgorithmType::SHA3_256 as u32,
                    role: 1,
                })
                .await?;
            let _: ProfileMessage = tokio::time::timeout(TEST_WATCHDOG, stream.receiver.lock().await.recv_message())
                .await
                .map_err(|e| Error::from_error(e, ErrorKind::NetworkError))??;
            streams.push(stream);
        }
        Ok(streams)
    }

    async fn secure_framed_stream(stream: TcpStream, stream_type: OmniSecureStreamType) -> Result<FramedStream> {
        let signer = OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "peer")?;
        let stream = OmniSecureStream::new(
            stream,
            stream_type,
            SessionOption::HANDSHAKE_MAX_FRAME_LENGTH,
            Some(signer),
            true,
            Duration::from_secs(5 * 60),
            Arc::new(ClockUtc),
            Arc::new(Mutex::new(ChaCha20Rng::seed_from_u64(2))),
        )
        .await?;
        let (reader, writer) = tokio::io::split(stream);
        Ok(FramedStream::new(reader, writer, SessionType::FileExchanger.max_frame_length()))
    }

    fn framed_stream(stream: TcpStream) -> FramedStream {
        let (reader, writer) = tokio::io::split(stream);
        FramedStream::new(reader, writer, SessionType::FileExchanger.max_frame_length())
    }

    fn test_addr() -> OmniAddr {
        OmniAddr::create_tcp("127.0.0.1".parse().unwrap(), 1)
    }

    fn padded_hello_frame(length: usize) -> Result<Bytes> {
        let mut padding = vec![0; length];
        loop {
            let frame = PaddedHelloMessage { padding: padding.clone() }.export()?;
            if frame.len() == length {
                return Ok(Bytes::from(frame));
            }
            padding.truncate(padding.len() - (frame.len() - length));
        }
    }

    struct PaddedHelloMessage {
        padding: Vec<u8>,
    }

    impl RocketPackStruct for PaddedHelloMessage {
        fn pack(encoder: &mut impl RocketPackEncoder, value: &Self) -> std::result::Result<(), RocketPackEncoderError> {
            encoder.write_map(2)?;
            encoder.write_u64(0)?;
            encoder.write_u32(SessionVersion::V1 as u32)?;
            encoder.write_u64(1)?;
            encoder.write_bytes(&value.padding)?;
            Ok(())
        }

        fn unpack(_decoder: &mut impl RocketPackDecoder) -> std::result::Result<Self, RocketPackDecoderError> {
            Err(RocketPackDecoderError::Other("test message is only used for sending"))
        }
    }

    struct DelayedTcpConnector {
        inner: Arc<LoopbackTcpConnector>,
        delay: Duration,
    }

    #[async_trait]
    impl ConnectionTcpConnector for DelayedTcpConnector {
        async fn connect(&self, addr: &OmniAddr) -> Result<TcpStream> {
            tokio::time::sleep(self.delay).await;
            self.inner.connect(addr).await
        }
    }

    async fn request_session(tcp_connector: &LoopbackTcpConnector, signer: &OmniSigner, addr: &OmniAddr, request_type: V1RequestType) -> Result<V1ResultType> {
        let stream = OmniSecureStream::new(
            tcp_connector.connect(addr).await?,
            OmniSecureStreamType::Connected,
            SessionOption::HANDSHAKE_MAX_FRAME_LENGTH,
            Some(signer.clone()),
            true,
            Duration::from_secs(5 * 60),
            Arc::new(ClockUtc),
            Arc::new(Mutex::new(ChaCha20Rng::seed_from_u64(1))),
        )
        .await?;
        let (reader, writer) = tokio::io::split(stream);
        let stream = FramedStream::new(reader, writer, SessionType::FileExchanger.max_frame_length());

        stream
            .sender
            .lock()
            .await
            .send_message_with::<HelloMessageCodec>(&HelloMessage { version: SessionVersion::V1 })
            .await?;
        let _: HelloMessage = stream.receiver.lock().await.recv_message_with::<HelloMessageCodec>().await?;

        stream
            .sender
            .lock()
            .await
            .send_message_with::<V1RequestMessageCodec>(&V1RequestMessage { request_type })
            .await?;
        let result: V1ResultMessage = stream.receiver.lock().await.recv_message_with::<V1ResultMessageCodec>().await?;

        Ok(result.result_type)
    }

    fn loopback_tcp_pair() -> (Arc<LoopbackTcpAccepter>, Arc<LoopbackTcpConnector>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (
            Arc::new(LoopbackTcpAccepter {
                receiver: TokioMutex::new(receiver),
            }),
            Arc::new(LoopbackTcpConnector { sender }),
        )
    }

    struct LoopbackTcpAccepter {
        receiver: TokioMutex<mpsc::UnboundedReceiver<(TcpStream, SocketAddr)>>,
    }

    #[async_trait]
    impl ConnectionTcpAccepter for LoopbackTcpAccepter {
        async fn accept(&self) -> Result<(TcpStream, SocketAddr)> {
            self.receiver
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(|| Error::new(ErrorKind::EndOfStream).with_message("loopback accepter is closed"))
        }

        async fn get_global_ip_addresses(&self) -> Result<Vec<IpAddr>> {
            Ok(Vec::new())
        }
    }

    #[async_trait]
    impl Shutdown for LoopbackTcpAccepter {
        async fn shutdown(&self) {}
    }

    struct LoopbackTcpConnector {
        sender: mpsc::UnboundedSender<(TcpStream, SocketAddr)>,
    }

    #[async_trait]
    impl ConnectionTcpConnector for LoopbackTcpConnector {
        async fn connect(&self, _addr: &OmniAddr) -> Result<TcpStream> {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
            let (client, server) = tokio::join!(TcpStream::connect(listener.local_addr()?), listener.accept());
            let client = client?;
            let (server, addr) = server?;
            client.set_nodelay(true)?;
            server.set_nodelay(true)?;

            self.sender
                .send((server, addr))
                .map_err(|_| Error::new(ErrorKind::EndOfStream).with_message("loopback accepter is closed"))?;

            Ok(client)
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TestMessage {
        pub value: String,
    }

    impl RocketPackStruct for TestMessage {
        fn pack(encoder: &mut impl RocketPackEncoder, value: &Self) -> std::result::Result<(), RocketPackEncoderError> {
            encoder.write_map(1)?;

            encoder.write_u64(0)?;
            encoder.write_string(value.value.as_str())?;

            Ok(())
        }

        fn unpack(decoder: &mut impl RocketPackDecoder) -> std::result::Result<Self, RocketPackDecoderError>
        where
            Self: Sized,
        {
            let mut value: Option<String> = None;

            let count = decoder.read_map()?;

            for _ in 0..count {
                match decoder.read_u64()? {
                    0 => value = Some(decoder.read_string()?),
                    _ => decoder.skip_field()?,
                }
            }

            Ok(Self {
                value: value.ok_or(RocketPackDecoderError::Other("missing field: value"))?,
            })
        }
    }
}
