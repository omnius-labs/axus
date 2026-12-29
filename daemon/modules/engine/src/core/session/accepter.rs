use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::{
    net::TcpStream,
    select,
    sync::{Mutex as TokioMutex, Semaphore, mpsc},
    task::JoinSet,
    time::{Instant, timeout_at},
};
use tracing::warn;

use omnius_core_base::{clock::Clock, sleeper::Sleeper};
use omnius_core_omnikit::generated::omni_sign::OmniSigner;
use omnius_core_omnikit::model::omni_addr::OmniAddr;
use omnius_core_omnikit::service::connection::secure::{OmniSecureStream, OmniSecureStreamType};

use crate::{
    base::{
        connection::{
            stream::{
                framed::FramedStream,
                packet::{FramedRecvExt as _, FramedSendExt as _},
            },
            tcp::accepter::ConnectionTcpAccepter,
        },
        lifecycle::{Shutdown, task_group::TaskGroup},
    },
    prelude::*,
    protocol::session::*,
};

use super::{
    message::{HelloMessage, SessionVersion, V1RequestMessage, V1RequestType, V1ResultMessage, V1ResultType},
    model::{Session, SessionHandshakeType, SessionOption, SessionType},
};

pub struct SessionAccepter {
    tcp_accepter: Arc<dyn ConnectionTcpAccepter + Send + Sync>,
    /// One receiver per use, each behind its own lock, so that waiting to accept one use never blocks accepting another.
    receivers: Arc<HashMap<SessionType, TokioMutex<mpsc::Receiver<QueuedSession>>>>,
    task_accepter: TaskAccepter,
    accept_wait_timeout: Duration,
}

/// An established Session waiting for its use to take it.
struct QueuedSession {
    session: Session,
    queued_at: Instant,
    accept_permit: Option<Arc<tokio::sync::OwnedSemaphorePermit>>,
}

impl SessionAccepter {
    /// `accept_limits` bounds the established Sessions of a use, including the ones waiting in its queue.
    #[allow(clippy::too_many_arguments)]
    pub async fn new_with_limits(
        tcp_accepter: Arc<dyn ConnectionTcpAccepter + Send + Sync>,
        signer: Arc<OmniSigner>,
        clock: Arc<dyn Clock + Send + Sync>,
        sleeper: Arc<dyn Sleeper + Send + Sync>,
        rng: Arc<Mutex<dyn rand::Rng + Send + Sync>>,
        supported_types: &[SessionType],
        option: SessionOption,
        accept_limits: &[(SessionType, Arc<Semaphore>)],
    ) -> Self {
        let accept_wait_timeout = option.handshake_timeout;
        let mut senders = HashMap::<SessionType, mpsc::Sender<QueuedSession>>::new();
        let mut receivers = HashMap::<SessionType, TokioMutex<mpsc::Receiver<QueuedSession>>>::new();

        for typ in supported_types {
            if senders.contains_key(typ) {
                continue;
            }
            let (tx, rx) = mpsc::channel(20);
            senders.insert(typ.clone(), tx);
            receivers.insert(typ.clone(), TokioMutex::new(rx));
        }

        let accept_limits: Arc<HashMap<SessionType, Arc<Semaphore>>> = Arc::new(accept_limits.iter().cloned().collect());
        let task_accepter = TaskAccepter::new(Arc::new(TokioMutex::new(senders)), tcp_accepter.clone(), signer, clock, rng, sleeper, option, accept_limits);
        task_accepter.run().await;

        Self {
            tcp_accepter,
            receivers: Arc::new(receivers),
            task_accepter,
            accept_wait_timeout,
        }
    }

    pub async fn accept(&self, typ: &SessionType) -> Result<Session> {
        let mut receiver = self
            .receivers
            .get(typ)
            .ok_or_else(|| Error::new(ErrorKind::UnsupportedType).with_message("unsupported session type"))?
            .lock()
            .await;

        loop {
            let queued = receiver.recv().await.ok_or_else(|| Error::new(ErrorKind::EndOfStream).with_message("receiver is closed"))?;
            // A Session nobody took within the wait time is dropped, which closes its connection and frees the queue slot.
            if queued.queued_at.elapsed() <= self.accept_wait_timeout {
                let mut session = queued.session;
                session._accept_permit = queued.accept_permit;
                return Ok(session);
            }
            warn!(address = queued.session.address.to_string(), "dropped an established session nobody accepted in time");
        }
    }
}

#[async_trait]
impl Shutdown for SessionAccepter {
    async fn shutdown(&self) {
        self.task_accepter.shutdown().await;

        self.tcp_accepter.shutdown().await;
    }
}

struct TaskAccepter {
    inner: Inner,
    tcp_accepter: Arc<dyn ConnectionTcpAccepter + Send + Sync>,
    sleeper: Arc<dyn Sleeper + Send + Sync>,
    tasks: TaskGroup,
}

impl TaskAccepter {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        senders: Arc<TokioMutex<HashMap<SessionType, mpsc::Sender<QueuedSession>>>>,
        tcp_accepter: Arc<dyn ConnectionTcpAccepter + Send + Sync>,
        signer: Arc<OmniSigner>,
        clock: Arc<dyn Clock + Send + Sync>,
        rng: Arc<Mutex<dyn rand::Rng + Send + Sync>>,
        sleeper: Arc<dyn Sleeper + Send + Sync>,
        option: SessionOption,
        accept_limits: Arc<HashMap<SessionType, Arc<Semaphore>>>,
    ) -> Self {
        let inner = Inner {
            senders,
            accept_limits,
            signer,
            clock,
            rng,
            option,
        };
        Self {
            inner,
            tcp_accepter,
            sleeper,
            tasks: TaskGroup::new(),
        }
    }

    pub async fn run(&self) {
        let sleeper = self.sleeper.clone();
        let tcp_accepter = self.tcp_accepter.clone();
        let inner = self.inner.clone();
        let token = self.tasks.token();
        if !self.tasks.spawn(async move {
            let semaphore = Arc::new(Semaphore::new(inner.option.max_pending_handshake_count));
            let mut handshakes = JoinSet::new();
            while !token.is_cancelled() {
                // 完了した task を残さず、TCP の受理を続ける
                while let Some(result) = handshakes.try_join_next() {
                    if let Err(e) = result {
                        warn!(error_message = e.to_string(), "handshake task failed");
                    }
                }
                select! {
                    biased;
                    _ = token.cancelled() => break,
                    result = handshakes.join_next(), if !handshakes.is_empty() => {
                        if let Some(Err(e)) = result {
                            warn!(error_message = e.to_string(), "handshake task failed");
                        }
                    }
                    result = tcp_accepter.accept() => {
                        let (stream, addr) = match result {
                            Ok(connection) => connection,
                            Err(e) => {
                                warn!(error_message = e.to_string(), "accept failed");
                                select! {
                                    _ = token.cancelled() => break,
                                    _ = sleeper.sleep(std::time::Duration::from_secs(1)) => {}
                                }
                                continue;
                            }
                        };
                        let deadline = Instant::now() + inner.option.handshake_timeout;
                        let Ok(permit) = semaphore.clone().try_acquire_owned() else {
                            warn!(address = %addr, "pending handshake limit reached");
                            drop(stream);
                            continue;
                        };
                        let inner = inner.clone();
                        let token = token.clone();
                        handshakes.spawn(async move {
                            let _permit = permit;
                            select! {
                                biased;
                                _ = token.cancelled() => {}
                                result = timeout_at(deadline, inner.handshake(stream, addr)) => {
                                    match result {
                                        Ok(Ok(())) => {}
                                        Ok(Err(e)) => warn!(address = %addr, error_message = e.to_string(), "handshake failed"),
                                        Err(e) => warn!(address = %addr, error_message = e.to_string(), "handshake timed out"),
                                    }
                                }
                            }
                        });
                    }
                }
            }
            // JoinSet を空にしてから破棄し、cancel された全 task の終了を待つ
            token.cancel();
            while let Some(result) = handshakes.join_next().await {
                if let Err(e) = result {
                    warn!(error_message = e.to_string(), "handshake task failed");
                }
            }
        }) {
            warn!("failed to start the session accept task");
        }
    }
}

#[async_trait]
impl Shutdown for TaskAccepter {
    async fn shutdown(&self) {
        self.tasks.shutdown().await;
    }
}

#[derive(Clone)]
struct Inner {
    senders: Arc<TokioMutex<HashMap<SessionType, mpsc::Sender<QueuedSession>>>>,
    accept_limits: Arc<HashMap<SessionType, Arc<Semaphore>>>,
    signer: Arc<OmniSigner>,
    clock: Arc<dyn Clock + Send + Sync>,
    rng: Arc<Mutex<dyn rand::Rng + Send + Sync>>,
    option: SessionOption,
}

impl Inner {
    async fn handshake(&self, stream: TcpStream, addr: SocketAddr) -> Result<()> {
        let stream = OmniSecureStream::new(
            stream,
            OmniSecureStreamType::Accepted,
            self.option.handshake_max_frame_length,
            Some(self.signer.as_ref().clone()),
            true,
            self.option.max_clock_skew,
            self.clock.clone(),
            self.rng.clone(),
        )
        .await?;
        let cert = stream
            .peer_cert()
            .cloned()
            .ok_or_else(|| Error::new(ErrorKind::InvalidFormat).with_message("Missing peer signature"))?;
        let (reader, writer) = tokio::io::split(stream);
        let stream = FramedStream::new(reader, writer, self.option.handshake_max_frame_length);

        let send_hello_message = HelloMessage { version: SessionVersion::V1 };
        stream.sender.lock().await.send_message_with::<HelloMessageCodec>(&send_hello_message).await?;
        let received_hello_message: HelloMessage = stream.receiver.lock().await.recv_message_with::<HelloMessageCodec>().await?;

        let version = send_hello_message.version & received_hello_message.version;

        if version.contains(SessionVersion::V1) {
            let received_session_request_message: V1RequestMessage = stream.receiver.lock().await.recv_message_with::<V1RequestMessageCodec>().await?;
            let typ = match received_session_request_message.request_type {
                V1RequestType::Unknown => None,
                V1RequestType::NodeFinder => Some(SessionType::NodeFinder),
                V1RequestType::FileExchanger => Some(SessionType::FileExchanger),
                V1RequestType::ProfileExchanger => Some(SessionType::ProfileExchanger),
            };

            let accept_permit = match typ.as_ref() {
                Some(typ) => match self.accept_limits.get(typ) {
                    Some(limit) => Some(Arc::new(limit.clone().acquire_owned().await.map_err(|e| Error::from_error(e, ErrorKind::UnexpectedError))?)),
                    None => None,
                },
                None => None,
            };
            let permit = match typ.as_ref() {
                Some(typ) => self.senders.lock().await.get(typ).cloned().and_then(|sender| sender.try_reserve_owned().ok()),
                None => None,
            };

            if let (Some(typ), Some(permit)) = (typ, permit) {
                let send_session_result_message = V1ResultMessage {
                    result_type: V1ResultType::Accept,
                };
                stream.sender.lock().await.send_message_with::<V1ResultMessageCodec>(&send_session_result_message).await?;

                stream.set_max_frame_length(typ.max_frame_length()).await;

                let session = Session {
                    typ,
                    address: OmniAddr::new(format!("tcp({addr})").as_str()),
                    handshake_type: SessionHandshakeType::Accepted,
                    cert,
                    stream,
                    _accept_permit: None,
                };
                permit.send(QueuedSession {
                    session,
                    queued_at: Instant::now(),
                    accept_permit,
                });
            } else {
                let send_session_result_message = V1ResultMessage {
                    result_type: V1ResultType::Reject,
                };
                stream.sender.lock().await.send_message_with::<V1ResultMessageCodec>(&send_session_result_message).await?;
            }

            Ok(())
        } else {
            Err(Error::new(ErrorKind::UnsupportedType).with_message(format!("Unsupported session version: {}", version.bits())))
        }
    }
}
