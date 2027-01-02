use std::{path::PathBuf, sync::Arc};

use tokio_util::bytes::Bytes;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::{
    core::file::{
        publisher::{FilePublisher, published_file_record::PublishedFileRecord},
        subscriber::{FileSubscriber, subscribed_file_record::SubscribedFileRecordStatus},
    },
    generated::axus::file::MAX_BLOCK_LENGTH,
    model::{
        AppendContentResult, FileName, PublishedFile, PublishedFileCancelResult, PublishedFileRemoveResult, SubscribedFile, SubscribedFileCancelResult, SubscribedFileContent,
        SubscribedFileOpenResult, SubscribedFileRemoveResult,
    },
    prelude::*,
    service::library::LibraryService,
};

/// Publishes files from uploads and from the Library, and subscribes to the files of other nodes.
pub struct FileService {
    pub(super) publisher: Arc<FilePublisher>,
    pub(super) subscriber: Arc<FileSubscriber>,
    pub(super) library: Arc<LibraryService>,
    /// Holds the content of an upload until it is published.
    pub(super) staging_dir: PathBuf,
    /// Largest declared size of an upload in bytes. Zero means no limit.
    pub(super) max_upload_size: i64,
    /// Receives the output of every subscribed file.
    pub(super) download_dir: PathBuf,
}

impl FileService {
    /// Declares an upload, whose content follows through [`Self::append_published_file_content`].
    pub async fn create_published_file(&self, file_name: &str, size: i64) -> Result<PublishedFile> {
        let file_name = FileName::parse(file_name)?;
        if size < 0 {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the declared size must not be negative"));
        }
        if self.max_upload_size > 0 && size > self.max_upload_size {
            return Err(Error::new(ErrorKind::TooLarge).with_message("the declared size is over api.max_upload_size"));
        }
        let file = self
            .publisher
            .create_published_file(&self.staging_dir, file_name.as_str(), size, MAX_BLOCK_LENGTH, None, 0)
            .await?;
        Ok(file.into())
    }

    /// Publishes a file of a Library root in place, without a copy.
    pub async fn create_published_file_from_library(&self, root_id: &str, relative: &str) -> Result<PublishedFile> {
        let source = self.library.resolve_file(root_id, relative)?;
        let file_name = source
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| Error::new(ErrorKind::InvalidFormat).with_message("the library file name is not UTF-8"))?;
        let file = self
            .publisher
            .import_library(&source.path.to_string_lossy(), file_name, source.size, source.modified_at, MAX_BLOCK_LENGTH)
            .await?;
        Ok(file.into())
    }

    pub async fn append_published_file_content(&self, id: &str, offset: i64, bytes: Bytes) -> Result<AppendContentResult> {
        self.publisher.append_content(id, offset, bytes).await
    }

    pub async fn get_published_file(&self, id: &str) -> Result<Option<PublishedFile>> {
        Ok(self.publisher.get_published_file(id).await?.map(PublishedFile::from))
    }

    pub async fn list_published_files(&self) -> Result<Vec<PublishedFile>> {
        Ok(self.publisher.list_published_files().await?.into_iter().map(PublishedFile::from).collect())
    }

    pub async fn cancel_published_file(&self, id: &str) -> Result<PublishedFileCancelResult> {
        Ok(match self.publisher.cancel_published_file(id).await? {
            None => PublishedFileCancelResult::NotFound,
            Some(PublishedFileRecord::Committed(_)) => PublishedFileCancelResult::Committed,
            Some(file) => PublishedFileCancelResult::Canceled(file.into()),
        })
    }

    pub async fn remove_published_file(&self, id: &str) -> Result<PublishedFileRemoveResult> {
        self.publisher.remove_published_file(id).await
    }

    /// Fetches a root hash and places its output in the download directory under the file name.
    pub async fn create_subscribed_file(&self, root_hash: &OmniHash, file_name: &str) -> Result<SubscribedFile> {
        let output_path = self.download_dir.join(FileName::parse(file_name)?.as_str());
        let output_path = output_path
            .to_str()
            .ok_or_else(|| Error::new(ErrorKind::InvalidFormat).with_message("the file name is not valid UTF-8"))?;
        let id = self.subscriber.subscribe(root_hash, output_path, None, 0).await?;
        self.get_subscribed_file(&id)
            .await?
            .ok_or_else(|| Error::new(ErrorKind::UnexpectedError).with_message("the subscribed file disappeared"))
    }

    pub async fn get_subscribed_file(&self, id: &str) -> Result<Option<SubscribedFile>> {
        Ok(self.subscriber.find_file(id).await?.map(SubscribedFile::from))
    }

    pub async fn list_subscribed_files(&self) -> Result<Vec<SubscribedFile>> {
        Ok(self.subscriber.list_files().await?.into_iter().map(SubscribedFile::from).collect())
    }

    /// Opens the output of a completed subscribed file.
    pub async fn open_subscribed_file_content(&self, id: &str) -> Result<SubscribedFileOpenResult> {
        let Some(subscribed_file) = self.subscriber.find_file(id).await? else {
            return Ok(SubscribedFileOpenResult::NotFound);
        };
        if subscribed_file.status != SubscribedFileRecordStatus::Completed {
            return Ok(SubscribedFileOpenResult::NotCompleted);
        }
        let file = tokio::fs::File::open(subscribed_file.output_path()).await?;
        let metadata = file.metadata().await?;
        Ok(SubscribedFileOpenResult::Opened(SubscribedFileContent {
            file,
            file_name: subscribed_file.output_name,
            size: metadata.len(),
            modified_at: metadata.modified().ok(),
        }))
    }

    pub async fn cancel_subscribed_file(&self, id: &str) -> Result<SubscribedFileCancelResult> {
        Ok(match self.subscriber.cancel(id).await? {
            None => SubscribedFileCancelResult::NotFound,
            Some(file) if file.status == SubscribedFileRecordStatus::Finalizing => SubscribedFileCancelResult::Finalizing,
            Some(file) => SubscribedFileCancelResult::Canceled(file.into()),
        })
    }

    pub async fn remove_subscribed_file(&self, id: &str) -> Result<SubscribedFileRemoveResult> {
        self.subscriber.remove(id).await
    }
}

#[cfg(test)]
mod tests {
    use testresult::TestResult;

    use omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType;

    use crate::{
        service::engine::{Engine, EngineConfig},
        test_support::TestEngine,
    };

    use super::*;

    #[tokio::test]
    async fn a_source_outside_the_configured_limits_is_rejected() -> TestResult {
        let dir = tempfile::tempdir()?;
        let library_root = dir.path().join("library");
        std::fs::create_dir(&library_root)?;
        std::fs::write(library_root.join("inside.txt"), b"inside")?;
        std::fs::write(dir.path().join("outside.txt"), b"outside")?;
        let engine = Engine::open(EngineConfig {
            library_roots: vec![library_root],
            max_upload_size: 10,
            ..TestEngine::config(dir.path().join("state"), vec![])
        })
        .await?;
        let root_id = engine.library.roots().next().unwrap().id.clone();

        let longest = "a".repeat(255);
        let too_long = "a".repeat(256);
        for (name, size, expected) in [
            (longest.as_str(), 10, None),
            (too_long.as_str(), 10, Some(ErrorKind::InvalidFormat)),
            ("../a", 10, Some(ErrorKind::InvalidFormat)),
            ("a", -1, Some(ErrorKind::InvalidFormat)),
            ("a", 11, Some(ErrorKind::TooLarge)),
        ] {
            let result = engine.file.create_published_file(name, size).await;
            assert_eq!(result.err().map(|error| error.kind().clone()), expected, "{name} of {size} bytes");
        }
        for (path, expected) in [("inside.txt", None), ("../outside.txt", Some(ErrorKind::InvalidFormat))] {
            let result = engine.file.create_published_file_from_library(&root_id, path).await;
            assert_eq!(result.err().map(|error| error.kind().clone()), expected, "{path}");
        }
        engine.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_subscribed_file_stays_in_the_download_directory_and_is_removed_only_after_a_cancel() -> TestResult {
        let dir = tempfile::tempdir()?;
        let engine = Engine::open(TestEngine::config(dir.path().join("state"), vec![])).await?;
        let root_hash = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root");

        let outside = dir.path().join("outside.bin");
        for name in ["../outside.bin", outside.to_str().unwrap()] {
            let error = engine.file.create_subscribed_file(&root_hash, name).await.err().unwrap();
            assert_eq!(error.kind(), &ErrorKind::InvalidFormat, "{name}");
        }

        let id = engine.file.create_subscribed_file(&root_hash, "a.bin").await?.id;
        assert!(matches!(engine.file.open_subscribed_file_content(&id).await?, SubscribedFileOpenResult::NotCompleted));
        assert_eq!(engine.file.remove_subscribed_file(&id).await?, SubscribedFileRemoveResult::Active);
        assert!(matches!(engine.file.cancel_subscribed_file(&id).await?, SubscribedFileCancelResult::Canceled(_)));
        assert_eq!(engine.file.remove_subscribed_file(&id).await?, SubscribedFileRemoveResult::Removed);
        assert_eq!(engine.file.remove_subscribed_file(&id).await?, SubscribedFileRemoveResult::NotFound);
        engine.shutdown().await;
        Ok(())
    }
}
