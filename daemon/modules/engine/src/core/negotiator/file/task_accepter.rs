use std::sync::Arc;

use async_trait::async_trait;
use tokio::select;
use tracing::warn;

use crate::{
    base::lifecycle::{Shutdown, task_group::TaskGroup},
    core::session::{accepter::SessionAccepter, model::SessionType},
    prelude::*,
};

use super::{exchange_context::ExchangeContext, exchange_handshake::ExchangeHandshake, exchange_session::ExchangeSession};

/// Accepts the Sessions that peers dialed, and keeps the ones for the root hashes this node provides.
pub struct TaskAccepter {
    ctx: Arc<ExchangeContext>,
    session_accepter: Arc<SessionAccepter>,
    tasks: TaskGroup,
}

#[async_trait]
impl Shutdown for TaskAccepter {
    async fn shutdown(&self) {
        self.tasks.shutdown().await;
    }
}

impl TaskAccepter {
    pub fn new(ctx: Arc<ExchangeContext>, session_accepter: Arc<SessionAccepter>) -> Arc<Self> {
        let tasks = TaskGroup::with_token(ctx.tasks.token().child_token());
        let v = Arc::new(Self { ctx, session_accepter, tasks });
        let this = v.clone();
        assert!(v.tasks.spawn(async move {
            let token = this.tasks.token();
            while !token.is_cancelled() {
                select! {
                    res = this.accept() => {
                        if let Err(error) = res {
                            warn!(error_message = error.to_string(), "accept failed");
                            // A failing accepter must not spin.
                            tokio::time::sleep(this.ctx.intervals.connect).await;
                        }
                    }
                    _ = token.cancelled() => break,
                }
            }
        }));
        v
    }

    async fn accept(&self) -> Result<()> {
        // A permit is taken before accepting, so the accepted Sessions never exceed the limit.
        let permit = self
            .ctx
            .accept_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| Error::from_error(e, ErrorKind::UnexpectedError))?;
        let session = self.session_accepter.accept(&SessionType::FileExchanger).await?;

        // The handshake waits for the peer, so it must not stop the next accept.
        let ctx = self.ctx.clone();
        let token = self.tasks.token();
        if !self.tasks.spawn(async move {
            let node_id = session.peer_node_id();
            let result = select! {
                result = ExchangeHandshake::accept(&session, ctx.intervals.receive_timeout(), |root_hash| ctx.can_exchange(&node_id, root_hash)) => result,
                _ = token.cancelled() => return,
            };
            match result {
                Ok(root_hash) => {
                    let id = ctx.next_session_id();
                    ctx.start_session(Arc::new(ExchangeSession::new(id, node_id, root_hash, session)), permit);
                }
                Err(error) => warn!(error_message = error.to_string(), "file exchange handshake failed"),
            }
        }) {
            debug!("a file exchange accept worker was not started because the accepter is stopping");
        }

        Ok(())
    }
}
