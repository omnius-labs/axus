use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

mod model;
mod output_locks;
mod output_publication;
mod repo;
mod store;
mod subscriber;
mod task_decoder;
mod util;

use chrono::Utc;
use omnius_core_base::{clock::Clock, sleeper::Sleeper, tsid::TsidProvider};
use omnius_core_omnikit::generated::omni_hash::OmniHash;

use self::subscriber::FileSubscriber;
#[cfg(test)]
pub(crate) use self::{model::SubscribedFileStatus as TestSubscribedFileStatus, subscriber::FileSubscriber as TestFileSubscriber};
use crate::{
    base::runtime::Shutdown,
    core::file_exchanger::{FetchedBlocks, ProvidedBlocks},
    model::{Subscription, SubscriptionOutput, SubscriptionStatus},
    prelude::*,
    service::file_name::FileName,
};

/// Requests content by root hash, reports the progress of each download and controls its output.
///
/// The service owns the decoding of the downloaded blocks and the placement of the output under the download directory.
/// Callers never see an output path: they read the output through [`Self::open_output`] and delete it through [`Self::remove`].
#[derive(Clone)]
pub struct SubscriptionService {
    file_subscriber: Arc<FileSubscriber>,
    download_dir: PathBuf,
}

impl SubscriptionService {
    /// Opens the subscription state under `state_dir` and starts decoding what it still holds.
    pub(crate) async fn open(
        state_dir: &Path,
        tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>,
        clock: Arc<dyn Clock<Utc> + Send + Sync>,
        sleeper: Arc<dyn Sleeper + Send + Sync>,
        download_dir: PathBuf,
    ) -> Result<Self> {
        let file_subscriber = FileSubscriber::new(state_dir, tsid_provider, clock, sleeper).await?;
        Ok(Self { file_subscriber, download_dir })
    }

    /// The blocks of downloaded content this service holds, for the exchange workers that serve them.
    pub(crate) fn provided_blocks(&self) -> Arc<dyn ProvidedBlocks> {
        self.file_subscriber.clone()
    }

    /// The downloads that still miss blocks and accept the blocks the exchange workers fetch.
    pub(crate) fn fetched_blocks(&self) -> Arc<dyn FetchedBlocks> {
        self.file_subscriber.clone()
    }

    /// Stops decoding and closes the subscription state.
    pub(crate) fn closer(&self) -> Arc<dyn Shutdown + Send + Sync> {
        self.file_subscriber.clone()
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
        let id = self.file_subscriber.subscribe(root_hash, output_path, None, 0).await?;
        self.find(&id)
            .await?
            .ok_or_else(|| Error::new(ErrorKind::UnexpectedError).with_message("the subscription disappeared"))
    }

    pub async fn find(&self, id: &str) -> Result<Option<Subscription>> {
        Ok(self.file_subscriber.find_file(id).await?.map(Subscription::from))
    }

    pub async fn list(&self) -> Result<Vec<Subscription>> {
        Ok(self.file_subscriber.list_files().await?.into_iter().map(Subscription::from).collect())
    }

    /// Stops a download and discards its temporary output, then reports the state it ended in.
    ///
    /// An unknown id is [`ErrorKind::NotFound`] and a subscription that is finalizing is [`ErrorKind::Reject`]:
    /// the output is being placed and the request is refused. Canceling a settled subscription changes nothing.
    pub async fn cancel(&self, id: &str) -> Result<Subscription> {
        let Some(current) = self.find(id).await? else {
            return Err(Error::new(ErrorKind::NotFound).with_message("no such subscription"));
        };
        if current.status == SubscriptionStatus::Finalizing {
            return Err(Error::new(ErrorKind::Reject).with_message("the subscription is finalizing"));
        }
        self.file_subscriber.cancel(id).await?;
        Ok(self.find(id).await?.unwrap_or(current))
    }

    /// Removes a settled subscription and, when `delete_output` is set, the output file at its destination.
    ///
    /// An unknown id is [`ErrorKind::NotFound`]. A subscription that is still downloading, decoding or finalizing is
    /// [`ErrorKind::Reject`], and nothing is deleted. A missing output file counts as deleted. Any other failure to delete
    /// the output is returned and leaves the subscription in place so that the request can be retried.
    pub async fn remove(&self, id: &str, delete_output: bool) -> Result<()> {
        let Some(current) = self.find(id).await? else {
            return Err(Error::new(ErrorKind::NotFound).with_message("no such subscription"));
        };
        if current.status.is_active() {
            return Err(Error::new(ErrorKind::Reject).with_message("cancel the subscription first"));
        }
        self.file_subscriber.remove(id, delete_output).await
    }

    /// Opens the finished output for reading, with the metadata that range handling needs.
    ///
    /// An unknown id or an output that no longer exists is [`ErrorKind::NotFound`]. A subscription that has not completed
    /// is [`ErrorKind::Reject`].
    pub async fn open_output(&self, id: &str) -> Result<SubscriptionOutput> {
        let (file, output) = self.file_subscriber.open_output(id).await?;
        let metadata = output.metadata().await?;
        Ok(SubscriptionOutput {
            name: file.output_name,
            size: metadata.len(),
            modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            file: output,
        })
    }
}

#[cfg(test)]
mod tests;
