use std::sync::Arc;

use async_trait::async_trait;
use tokio::select;
use tracing::warn;

use omnius_core_base::sleeper::Sleeper;

use crate::base::lifecycle::{Shutdown, task_group::TaskGroup};

use super::exchange_context::ExchangeContext;

/// Keeps what the Session workers read up to date: the root hashes that are provided and fetched, and the nodes to unchoke.
pub struct TaskUpkeep {
    tasks: TaskGroup,
}

#[async_trait]
impl Shutdown for TaskUpkeep {
    async fn shutdown(&self) {
        self.tasks.shutdown().await;
    }
}

impl TaskUpkeep {
    pub fn new(ctx: Arc<ExchangeContext>, sleeper: Arc<dyn Sleeper + Send + Sync>) -> Arc<Self> {
        let tasks = TaskGroup::with_token(ctx.tasks.token().child_token());
        let token = tasks.token();
        let refresh_token = token.clone();
        assert!(tasks.spawn({
            let ctx = ctx.clone();
            let sleeper = sleeper.clone();
            async move {
                while !refresh_token.is_cancelled() {
                    select! {
                        _ = async {
                            if let Err(error) = ctx.refresh_root_hashes().await {
                                warn!(error_message = error.to_string(), "refreshing the root hashes failed");
                            }
                            sleeper.sleep(ctx.intervals.connect).await;
                        } => {}
                        _ = refresh_token.cancelled() => break,
                    }
                }
            }
        }));
        assert!(tasks.spawn(async move {
            while !token.is_cancelled() {
                select! {
                    _ = async {
                        ctx.decide_choke();
                        sleeper.sleep(ctx.intervals.status_cycle).await;
                    } => {}
                    _ = token.cancelled() => break,
                }
            }
        }));
        Arc::new(Self { tasks })
    }
}
