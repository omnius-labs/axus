use std::{path::PathBuf, sync::Arc};

use tokio_util::bytes::Bytes;

use crate::{
    core::negotiator::{FileExchanger, PublicationView},
    generated::axus::file::MAX_BLOCK_LENGTH,
    model::{AppendContentResult, Publication, PublicationRemoveResult},
    prelude::*,
    service::{file_name::FileName, library::LibraryService},
};

/// Imports files to publish and reports their progress until they are committed.
#[derive(Clone)]
pub struct PublicationService {
    file_exchanger: Arc<FileExchanger>,
    library: LibraryService,
    staging_dir: PathBuf,
    max_upload_size: Option<u64>,
}

impl PublicationService {
    pub(crate) fn new(file_exchanger: Arc<FileExchanger>, library: LibraryService, staging_dir: PathBuf, max_upload_size: Option<u64>) -> Self {
        Self {
            file_exchanger,
            library,
            staging_dir,
            max_upload_size,
        }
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
            .file_exchanger
            .file_publisher()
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
            .file_exchanger
            .file_publisher()
            .import_library(path, &source.file_name, source.size, source.modified_at, MAX_BLOCK_LENGTH)
            .await?;
        Ok(Publication::from_uncommitted(file))
    }

    pub async fn append_content(&self, id: &str, offset: i64, bytes: Bytes) -> Result<AppendContentResult> {
        self.file_exchanger.file_publisher().append_content(id, offset, bytes).await
    }

    pub async fn get(&self, id: &str) -> Result<Option<Publication>> {
        Ok(self.file_exchanger.file_publisher().get_publication(id).await?.map(Self::publication_from_view))
    }

    pub async fn list(&self) -> Result<Vec<Publication>> {
        Ok(self
            .file_exchanger
            .file_publisher()
            .list_publications()
            .await?
            .into_iter()
            .map(Self::publication_from_view)
            .collect())
    }

    pub async fn cancel(&self, id: &str) -> Result<bool> {
        self.file_exchanger.file_publisher().cancel_publication(id).await
    }

    pub async fn remove(&self, id: &str) -> Result<PublicationRemoveResult> {
        self.file_exchanger.file_publisher().remove_publication(id).await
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
