use std::sync::Arc;

use async_trait::async_trait;
use tokio::{
    select,
    sync::{Mutex as TokioMutex, mpsc},
};

use omnius_core_base::sleeper::Sleeper;

use crate::{
    base::lifecycle::{Shutdown, task_group::TaskGroup},
    core::session::{
        accepter::SessionAccepter,
        model::{SessionHandshakeType, SessionType},
    },
    prelude::*,
};

use super::{node_finder::NodeFinderOption, session_registry::SessionRegistry, session_status::SessionStatus};

pub struct TaskAccepter {
    sessions: Arc<SessionRegistry>,
    session_sender: Arc<TokioMutex<mpsc::Sender<SessionStatus>>>,
    session_accepter: Arc<SessionAccepter>,
    sleeper: Arc<dyn Sleeper + Send + Sync>,
    option: NodeFinderOption,
    tasks: TaskGroup,
}

#[async_trait]
impl Shutdown for TaskAccepter {
    async fn shutdown(&self) {
        self.tasks.shutdown().await;
    }
}

impl TaskAccepter {
    pub async fn new(
        sessions: Arc<SessionRegistry>,
        session_sender: Arc<TokioMutex<mpsc::Sender<SessionStatus>>>,
        session_accepter: Arc<SessionAccepter>,
        sleeper: Arc<dyn Sleeper + Send + Sync>,
        option: NodeFinderOption,
    ) -> Result<Arc<Self>> {
        let v = Arc::new(Self {
            sessions,
            session_sender,
            session_accepter,
            sleeper,
            option,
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
                        this.sleeper.sleep(std::time::Duration::from_secs(1)).await;
                        let res = this.accept().await;
                        if let Err(e) = res {
                            warn!("{:?}", e);
                        }
                    } => {}
                    _ = token.cancelled() => break,
                }
            }
        }) {
            return Err(Error::new(ErrorKind::UnexpectedError).with_message("failed to start the accept task"));
        }

        Ok(())
    }

    async fn accept(&self) -> Result<()> {
        let session_count = self.sessions.count_by_handshake_type(&SessionHandshakeType::Accepted).await;
        if session_count >= self.option.max_accepted_session_count {
            return Ok(());
        }

        let session = self.session_accepter.accept(&SessionType::NodeFinder).await?;
        let status = SessionStatus::new(session);

        self.session_sender
            .lock()
            .await
            .send(status)
            .await
            .map_err(|e| Error::from_error(e, ErrorKind::UnexpectedError))?;

        Ok(())
    }
}
