use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

mod model;
mod publisher;
mod repo;
mod store;
mod task_encoder;
mod util;

use chrono::Utc;
use omnius_core_base::{clock::Clock, sleeper::Sleeper, tsid::TsidProvider};
use tokio_util::bytes::Bytes;

#[cfg(test)]
pub(crate) use self::publisher::FilePublisher as TestFilePublisher;
use self::{publisher::FilePublisher, store::PublicationView};
use crate::{
    base::runtime::Shutdown,
    core::file_exchanger::ProvidedBlocks,
    generated::axus::file::MAX_BLOCK_LENGTH,
    model::{AppendContentResult, Publication, PublicationRemoveResult},
    prelude::*,
    service::{file_name::FileName, library::LibraryService},
};

/// Imports files to publish and reports their progress until they are committed.
///
/// The service owns the encoding and the stored publications. Two outcomes are the ones a Profile update will follow: a commit
/// is the moment [`Self::get`] and [`Self::list`] report a [`Publication`] with a root hash, and a removal is
/// [`PublicationRemoveResult::Removed`]. A canceled import never reaches the first.
#[derive(Clone)]
pub struct PublicationService {
    file_publisher: Arc<FilePublisher>,
    library: LibraryService,
    staging_dir: PathBuf,
    max_upload_size: Option<u64>,
}

impl PublicationService {
    /// Opens the publication state under `state_dir` and starts encoding what it still holds.
    pub(crate) async fn open(
        state_dir: &Path,
        tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>,
        clock: Arc<dyn Clock<Utc> + Send + Sync>,
        sleeper: Arc<dyn Sleeper + Send + Sync>,
        library: LibraryService,
        staging_dir: PathBuf,
        max_upload_size: Option<u64>,
    ) -> Result<Self> {
        let file_publisher = FilePublisher::new(state_dir, tsid_provider, clock, sleeper).await?;
        Ok(Self {
            file_publisher,
            library,
            staging_dir,
            max_upload_size,
        })
    }

    /// The committed blocks this service holds, for the exchange workers that serve them.
    pub(crate) fn provided_blocks(&self) -> Arc<dyn ProvidedBlocks> {
        self.file_publisher.clone()
    }

    /// Stops encoding and closes the publication state.
    pub(crate) fn closer(&self) -> Arc<dyn Shutdown + Send + Sync> {
        self.file_publisher.clone()
    }

    /// Declares an upload of `size` bytes named `file_name`. The content follows through [`Self::append_content`],
    /// and the publication commits when the received size reaches the declared size.
    ///
    /// The bytes are staged under the engine's own directory. The name must be a single path component of at most 255 bytes
    /// ([`ErrorKind::InvalidFormat`]), the size must not be negative ([`ErrorKind::InvalidFormat`]) and must not exceed
    /// the configured upload limit ([`ErrorKind::TooLarge`]).
    pub async fn create_upload(&self, file_name: &str, size: i64) -> Result<Publication> {
        FileName::validate(file_name)?;
        let declared = u64::try_from(size).map_err(|_| Error::new(ErrorKind::InvalidFormat).with_message("the declared size must not be negative"))?;
        if self.max_upload_size.is_some_and(|limit| declared > limit) {
            return Err(Error::new(ErrorKind::TooLarge).with_message("the declared size is over the upload limit"));
        }
        let file = self
            .file_publisher
            .create_publication(&self.staging_dir, file_name, size, MAX_BLOCK_LENGTH, None, 0)
            .await?;
        Ok(Publication::from_uncommitted(file))
    }

    /// Publishes a regular file under a Library root in place, without copying it.
    ///
    /// The publisher checks the file's size and modification time again when it reads the file.
    pub async fn create_from_library(&self, root_id: &str, relative_path: &str) -> Result<Publication> {
        let source = self.library.source(root_id, relative_path).await?;
        let path = source
            .path
            .to_str()
            .ok_or_else(|| Error::new(ErrorKind::InvalidFormat).with_message("the library path is not valid UTF-8"))?;
        let file = self
            .file_publisher
            .import_library(path, &source.file_name, source.size, source.modified_at, MAX_BLOCK_LENGTH)
            .await?;
        Ok(Publication::from_uncommitted(file))
    }

    pub async fn append_content(&self, id: &str, offset: i64, bytes: Bytes) -> Result<AppendContentResult> {
        self.file_publisher.append_content(id, offset, bytes).await
    }

    pub async fn get(&self, id: &str) -> Result<Option<Publication>> {
        Ok(self.file_publisher.get_publication(id).await?.map(Self::publication_from_view))
    }

    pub async fn list(&self) -> Result<Vec<Publication>> {
        Ok(self.file_publisher.list_publications().await?.into_iter().map(Self::publication_from_view).collect())
    }

    pub async fn cancel(&self, id: &str) -> Result<bool> {
        self.file_publisher.cancel_publication(id).await
    }

    pub async fn remove(&self, id: &str) -> Result<PublicationRemoveResult> {
        self.file_publisher.remove_publication(id).await
    }

    fn publication_from_view(view: PublicationView) -> Publication {
        match view {
            PublicationView::Uncommitted(file) => Publication::from_uncommitted(file),
            PublicationView::Committed(record, _file) => {
                Publication::from_committed(record.publication_id, record.file_name, record.size, record.root_hash, record.created_at, record.updated_at)
            }
        }
    }
}

#[cfg(test)]
mod tests;
