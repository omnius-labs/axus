use omnius_axus_engine::model::Publication;

use crate::{state::DaemonState, usecase::error::UsecaseError, usecase::file_name::FileName};

/// Where the bytes of a new publication come from.
pub enum PublicationSource {
    /// A declared upload that a client sends in chunks afterwards.
    Upload { file_name: String, size: i64 },
    /// A regular file under a configured Library root, read in place.
    Library { root_id: String, path: String },
}

/// Resolves a source and creates the publication for it.
pub struct CreatePublication<'a> {
    state: &'a DaemonState,
}

impl<'a> CreatePublication<'a> {
    pub fn new(state: &'a DaemonState) -> Self {
        Self { state }
    }

    pub async fn run(&self, source: PublicationSource) -> Result<Publication, UsecaseError> {
        match source {
            PublicationSource::Library { root_id, path } => {
                let (path, size, modified_at) = self.state.library().resolve_file(&root_id, &path)?;
                let file_name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| UsecaseError::Invalid("the library file name is not UTF-8".to_string()))?;
                Ok(self
                    .state
                    .engine()
                    .publications()
                    .create_from_library(&path.to_string_lossy(), file_name, size, modified_at)
                    .await?)
            }
            PublicationSource::Upload { file_name, size } => {
                FileName::validate(&file_name)?;
                if size < 0 {
                    return Err(UsecaseError::Invalid("the declared size must not be negative".to_string()));
                }
                if self.state.conf.api.max_upload_size > 0 && size > self.state.conf.api.max_upload_size {
                    return Err(UsecaseError::TooLarge("the declared size is over api.max_upload_size".to_string()));
                }
                Ok(self.state.engine().publications().create(&self.state.uploads_dir(), &file_name, size).await?)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use omnius_axus_engine::model::PublicationStatus;
    use omnius_core_base::error::OmniError as _;

    use crate::{error::ErrorKind, usecase::test_support::TestState};

    use super::*;

    fn upload(file_name: &str, size: i64) -> PublicationSource {
        PublicationSource::Upload {
            file_name: file_name.to_string(),
            size,
        }
    }

    #[tokio::test]
    async fn an_upload_declaration_creates_a_receiving_publication() {
        let test = TestState::open(vec![], 0).await;
        let publication = CreatePublication::new(&test.state).run(upload("a.bin", 4)).await.unwrap();
        assert_eq!(publication.status, PublicationStatus::Receiving);
        assert_eq!(publication.file_name, "a.bin");
        assert_eq!(publication.size, 4);
        test.close().await;
    }

    #[tokio::test]
    async fn an_upload_declaration_is_checked_before_anything_is_created() {
        let test = TestState::open(vec![], 10).await;
        let create = CreatePublication::new(&test.state);
        assert!(matches!(create.run(upload("../a.bin", 4)).await, Err(UsecaseError::Invalid(_))));
        assert!(matches!(create.run(upload("a.bin", -1)).await, Err(UsecaseError::Invalid(_))));
        assert!(matches!(create.run(upload("a.bin", 11)).await, Err(UsecaseError::TooLarge(_))));
        assert!(create.run(upload("a.bin", 10)).await.is_ok(), "the limit itself is allowed");
        assert_eq!(test.state.engine().publications().list().await.unwrap().len(), 1);
        test.close().await;
    }

    #[tokio::test]
    async fn an_unlimited_upload_size_accepts_a_large_declaration() {
        let test = TestState::open(vec![], 0).await;
        assert!(CreatePublication::new(&test.state).run(upload("big.bin", i64::MAX)).await.is_ok());
        test.close().await;
    }

    #[tokio::test]
    async fn a_library_file_is_resolved_and_published_in_place() {
        let library = tempfile::tempdir().unwrap();
        std::fs::create_dir(library.path().join("sub")).unwrap();
        std::fs::write(library.path().join("sub/movie.bin"), b"library bytes").unwrap();
        let test = TestState::open(vec![library.path().to_path_buf()], 0).await;
        let root_id = test.state.library().list()[0].id.clone();
        let create = CreatePublication::new(&test.state);

        let publication = create
            .run(PublicationSource::Library {
                root_id: root_id.clone(),
                path: "sub/movie.bin".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(publication.file_name, "movie.bin");
        assert_eq!(publication.size, 13);

        for path in ["../movie.bin", "/etc/passwd", "sub", "missing.bin"] {
            let result = create
                .run(PublicationSource::Library {
                    root_id: root_id.clone(),
                    path: path.to_string(),
                })
                .await;
            assert!(matches!(result, Err(UsecaseError::Daemon(_)) | Err(UsecaseError::Io(_))), "{path}");
        }
        let unknown = create
            .run(PublicationSource::Library {
                root_id: "unknown".to_string(),
                path: "sub/movie.bin".to_string(),
            })
            .await;
        match unknown {
            Err(UsecaseError::Daemon(error)) => assert_eq!(*error.kind(), ErrorKind::NotFound),
            other => panic!("unexpected {:?}", other.map(|_| ())),
        }
        assert_eq!(test.state.engine().publications().list().await.unwrap().len(), 1);
        test.close().await;
    }
}
