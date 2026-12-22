use std::sync::Arc;

use async_trait::async_trait;
use tokio::select;
use tracing::warn;

use crate::{
    base::{
        connection::{FramedRecvExt as _, FramedSendExt as _},
        lifecycle::{Shutdown, TaskGroup},
    },
    core::session::{SessionAccepter, model::SessionType},
    generated::axus::profile::ExchangeMessage,
    model::ProfileId,
    prelude::*,
    protocol::profile::ExchangeMessageCodec,
};

use super::*;

/// Accepts the Sessions peers dialed for a Profile and runs one serve worker per Session.
pub struct TaskAccepter {
    profile_store: Arc<ProfileStore>,
    session_accepter: Arc<SessionAccepter>,
    intervals: ProfileExchangerIntervals,
    tasks: TaskGroup,
}

#[async_trait]
impl Shutdown for TaskAccepter {
    async fn shutdown(&self) {
        self.tasks.shutdown().await;
    }
}

impl TaskAccepter {
    pub fn new(profile_store: Arc<ProfileStore>, session_accepter: Arc<SessionAccepter>, intervals: ProfileExchangerIntervals) -> Arc<Self> {
        let v = Arc::new(Self {
            profile_store,
            session_accepter,
            intervals,
            tasks: TaskGroup::new(),
        });
        let this = v.clone();
        assert!(v.tasks.spawn(async move {
            let token = this.tasks.token();
            while !token.is_cancelled() {
                select! {
                    result = this.accept() => {
                        if let Err(error) = result {
                            warn!(error_message = error.to_string(), "profile exchange accept failed");
                            select! {
                                _ = tokio::time::sleep(this.intervals.accept_retry) => {}
                                _ = token.cancelled() => break,
                            }
                        }
                    }
                    _ = token.cancelled() => break,
                }
            }
        }));
        v
    }

    // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
    #[cfg(test)]
    pub async fn active_worker_count(&self) -> usize {
        self.tasks.active_task_count().saturating_sub(1)
    }

    async fn accept(&self) -> Result<()> {
        let token = self.tasks.token();
        let session = select! {
            session = self.session_accepter.accept(&SessionType::ProfileExchanger) => session?,
            _ = token.cancelled() => return Ok(()),
        };

        let profile_store = self.profile_store.clone();
        let receive_timeout = self.intervals.receive_timeout;
        let worker_token = token.clone();
        if !self.tasks.spawn(async move {
            let result = Self::serve_session(session, profile_store, receive_timeout, worker_token).await;
            if let Err(error) = result {
                debug!(error_message = error.to_string(), "profile exchange serve session ended");
            }
        }) {
            debug!("a profile exchange serve worker was not started because the accepter is stopping");
        }

        Ok(())
    }

    /// Answers Requests until the peer closes, the receive deadline passes, or shutdown begins.
    async fn serve_session(
        session: crate::core::session::model::Session,
        profile_store: Arc<ProfileStore>,
        receive_timeout: std::time::Duration,
        cancellation_token: tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        session.stream.set_receive_timeout(receive_timeout);

        loop {
            let mut receiver = session.stream.receiver.lock().await;
            let message = select! {
                message = receiver.recv_message_with::<ExchangeMessageCodec>() => message?,
                _ = cancellation_token.cancelled() => return Ok(()),
            };
            drop(receiver);

            let ExchangeMessage::Request { profile_id } = message else {
                return Err(Error::new(ErrorKind::InvalidFormat).with_message("unexpected message instead of a profile request"));
            };
            let id = ProfileId::parse(&profile_id)?;
            let response = match profile_store.get(&id).await? {
                Some(profile) => ExchangeMessage::Response { profile: profile.to_wire() },
                None => ExchangeMessage::NotFound { profile_id: profile_id.clone() },
            };
            select! {
                result = async {
                    session.stream.sender.lock().await.send_message_with::<ExchangeMessageCodec>(&response).await
                } => result?,
                _ = cancellation_token.cancelled() => return Ok(()),
            }
        }
    }
}
