use std::{path::PathBuf, sync::Arc};

use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::{core::negotiator::FileExchanger, model::Subscription, prelude::*, service::file_name::FileName};

/// Requests content by root hash and reports the progress of each download.
#[derive(Clone)]
pub struct SubscriptionService {
    file_exchanger: Arc<FileExchanger>,
    download_dir: PathBuf,
}

impl SubscriptionService {
    pub(crate) fn new(file_exchanger: Arc<FileExchanger>, download_dir: PathBuf) -> Self {
        Self { file_exchanger, download_dir }
    }

    /// Requests the content of `root_hash` and places the output at `file_name` under the configured download directory.
    ///
    /// The name must be a single path component of at most 255 bytes ([`ErrorKind::InvalidFormat`]).
    /// A caller cannot choose another directory.
    pub async fn subscribe(&self, root_hash: &OmniHash, file_name: &str) -> Result<Subscription> {
        FileName::validate(file_name)?;
        let output_path = self.download_dir.join(file_name);
        let output_path = output_path
            .to_str()
            .ok_or_else(|| Error::new(ErrorKind::InvalidFormat).with_message("the output path is not valid UTF-8"))?;
        let id = self.file_exchanger.file_subscriber().subscribe(root_hash, output_path, None, 0).await?;
        self.find(&id)
            .await?
            .ok_or_else(|| Error::new(ErrorKind::UnexpectedError).with_message("the subscription disappeared"))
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

#[cfg(test)]
mod tests;
