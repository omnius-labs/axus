use std::sync::Arc;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::{core::negotiator::FileExchanger, model::Subscription, prelude::*};

/// Requests content by root hash and reports the progress of each download.
#[derive(Clone)]
pub struct SubscriptionService {
    file_exchanger: Arc<FileExchanger>,
}

impl SubscriptionService {
    pub(crate) fn new(file_exchanger: Arc<FileExchanger>) -> Self {
        Self { file_exchanger }
    }

    pub async fn subscribe(&self, root_hash: &OmniHash, output_path: &str) -> Result<String> {
        self.file_exchanger.file_subscriber().subscribe(root_hash, output_path, None, 0).await
    }

    pub async fn find(&self, id: &str) -> Result<Option<Subscription>> {
        Ok(self.file_exchanger.file_subscriber().find_file(id).await?.map(Subscription::from))
    }

    pub async fn list(&self) -> Result<Vec<Subscription>> {
        Ok(self.file_exchanger.file_subscriber().list_files().await?.into_iter().map(Subscription::from).collect())
    }

    pub async fn cancel(&self, id: &str) -> Result<()> {
        self.file_exchanger.file_subscriber().cancel(id).await
    }

    pub async fn remove(&self, id: &str) -> Result<()> {
        self.file_exchanger.file_subscriber().remove(id).await
    }
}
