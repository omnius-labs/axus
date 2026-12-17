use std::path::{Path, PathBuf};

use testresult::TestResult;

use crate::{
    engine::{Engine, EngineOption},
    model::{AppendContentResult, PublicationRemoveResult, PublicationStatus},
    test_support::Watchdog,
};

use super::*;

/// Helpers shared by the publication service tests.
struct Harness {
    engine: Engine,
    state_dir: PathBuf,
}

impl Harness {
    async fn start(base: &Path, option: EngineOption) -> Result<Self> {
        let state_dir = base.join("node");
        let engine = Engine::start(&state_dir, "127.0.0.1:0", option).await?;
        Ok(Self { engine, state_dir })
    }

    fn limited(max_upload_size: Option<u64>) -> EngineOption {
        EngineOption {
            max_upload_size,
            ..Default::default()
        }
    }

    fn with_library(root: &Path) -> EngineOption {
        EngineOption {
            library_roots: vec![root.to_path_buf()],
            ..Default::default()
        }
    }

    fn publications(&self) -> &PublicationService {
        self.engine.publications()
    }

    async fn count(&self) -> Result<usize> {
        Ok(self.publications().list().await?.len())
    }

    fn only_root_id(&self) -> String {
        self.engine.library().roots().remove(0).id
    }

    async fn wait_committed(&self, id: &str) -> TestResult {
        Watchdog::wait_for("the publication commits", || {
            let (publications, id) = (self.publications().clone(), id.to_string());
            async move {
                publications
                    .get(&id)
                    .await
                    .unwrap()
                    .is_some_and(|publication| publication.status == PublicationStatus::Committed)
            }
        })
        .await
    }
}

#[tokio::test]
async fn an_upload_name_of_255_bytes_passes_and_256_fails() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), Harness::limited(None)).await?;

    assert!(harness.publications().create_upload(&"a".repeat(255), 1).await.is_ok());
    let error = harness.publications().create_upload(&"a".repeat(256), 1).await.unwrap_err();
    assert_eq!(error.kind(), &ErrorKind::InvalidFormat);
    assert_eq!(harness.count().await?, 1);
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn an_upload_name_that_is_not_one_path_component_creates_nothing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), Harness::limited(None)).await?;

    for name in ["", ".", "..", "../a.bin", "a/b.bin", "/etc/a.bin", "a\\b.bin", "c:a.bin"] {
        let error = harness.publications().create_upload(name, 1).await.unwrap_err();
        assert_eq!(error.kind(), &ErrorKind::InvalidFormat, "{name:?}");
    }
    assert_eq!(harness.count().await?, 0);
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn the_declared_size_is_checked_against_the_configured_limit() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), Harness::limited(Some(10))).await?;

    assert!(harness.publications().create_upload("at-limit.bin", 10).await.is_ok(), "the limit itself is allowed");
    assert_eq!(harness.publications().create_upload("over.bin", 11).await.unwrap_err().kind(), &ErrorKind::TooLarge);
    assert_eq!(
        harness.publications().create_upload("negative.bin", -1).await.unwrap_err().kind(),
        &ErrorKind::InvalidFormat
    );
    assert_eq!(harness.count().await?, 1);
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn an_unlimited_setting_accepts_any_non_negative_declaration() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), Harness::limited(None)).await?;

    assert!(harness.publications().create_upload("zero.bin", 0).await.is_ok());
    assert!(harness.publications().create_upload("huge.bin", i64::MAX).await.is_ok());
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn staged_content_stays_under_the_state_directory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), Harness::limited(None)).await?;

    let publication = harness.publications().create_upload("staged.bin", 4).await?;
    let accepted = harness.publications().append_content(&publication.id, 0, vec![1, 2].into()).await?;
    assert_eq!(accepted, AppendContentResult::Accepted { received_bytes: 2 });

    let staged: Vec<_> = std::fs::read_dir(harness.state_dir.join("uploads"))?.collect::<std::io::Result<_>>()?;
    assert_eq!(staged.len(), 1, "one staged file under the staging directory");
    assert_eq!(std::fs::metadata(staged[0].path())?.len(), 2);
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_library_file_is_published_in_place_and_left_alone() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("library");
    std::fs::create_dir_all(root.join("sub"))?;
    let file = root.join("sub/movie.bin");
    std::fs::write(&file, b"library bytes")?;
    let harness = Harness::start(dir.path(), Harness::with_library(&root)).await?;
    let root_id = harness.only_root_id();

    let publication = harness.publications().create_from_library(&root_id, "sub/movie.bin").await?;
    assert_eq!(publication.file_name, "movie.bin");
    assert_eq!(publication.size, 13);
    // The commit compares the size and the modification time recorded at selection with the file on disk, so reaching Committed
    // shows that the two sides measure the time in the same unit.
    harness.wait_committed(&publication.id).await?;
    assert_eq!(std::fs::read(&file)?, b"library bytes", "the library file is still there and unchanged");
    assert!(
        std::fs::read_dir(harness.state_dir.join("uploads"))?.next().is_none(),
        "nothing was copied to the staging directory"
    );
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_library_file_with_an_old_modification_time_still_commits() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("library");
    std::fs::create_dir_all(&root)?;
    let file = root.join("old.bin");
    std::fs::write(&file, b"old bytes")?;
    std::fs::File::options()
        .write(true)
        .open(&file)?
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::new(1_000_000_000, 123_456_789))?;
    let harness = Harness::start(dir.path(), Harness::with_library(&root)).await?;

    let publication = harness.publications().create_from_library(&harness.only_root_id(), "old.bin").await?;
    harness.wait_committed(&publication.id).await?;
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_library_source_that_escapes_or_is_not_a_regular_file_creates_nothing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("library");
    std::fs::create_dir_all(root.join("sub"))?;
    std::fs::write(root.join("a.bin"), b"a")?;
    std::fs::write(dir.path().join("secret.bin"), b"secret")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path().join("secret.bin"), root.join("link-out.bin"))?;
    let harness = Harness::start(dir.path(), Harness::with_library(&root)).await?;
    let root_id = harness.only_root_id();
    let absolute = dir.path().join("secret.bin").to_string_lossy().to_string();

    for path in [absolute.as_str(), "../secret.bin", "sub/../../secret.bin", "sub", "", "missing.bin", "link-out.bin"] {
        if cfg!(not(unix)) && path == "link-out.bin" {
            continue;
        }
        assert!(harness.publications().create_from_library(&root_id, path).await.is_err(), "{path:?}");
    }
    let unknown = harness.publications().create_from_library("unknown", "a.bin").await.unwrap_err();
    assert_eq!(unknown.kind(), &ErrorKind::NotFound);
    assert_eq!(harness.count().await?, 0);
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_commit_and_a_removal_are_reported_through_the_service() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), Harness::limited(None)).await?;

    let publication = harness.publications().create_upload("a.bin", 3).await?;
    assert_eq!(publication.status, PublicationStatus::Receiving);
    assert!(publication.root_hash.is_none(), "nothing is committed before the content arrives");
    assert_eq!(
        harness.publications().append_content(&publication.id, 0, Bytes::from_static(b"abc")).await?,
        AppendContentResult::Accepted { received_bytes: 3 }
    );
    harness.wait_committed(&publication.id).await?;
    let committed = harness.publications().get(&publication.id).await?.expect("the publication exists");
    assert!(committed.root_hash.is_some(), "a commit is observable as the root hash of a committed publication");

    assert_eq!(harness.publications().remove(&publication.id).await?, PublicationRemoveResult::Removed);
    assert!(
        harness.publications().get(&publication.id).await?.is_none(),
        "a removal is observable as the absence of the publication"
    );
    assert_eq!(harness.publications().remove(&publication.id).await?, PublicationRemoveResult::NotFound);
    harness.engine.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_canceled_upload_leaves_no_committed_publication() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = Harness::start(dir.path(), Harness::limited(None)).await?;

    let publication = harness.publications().create_upload("a.bin", 6).await?;
    harness.publications().append_content(&publication.id, 0, Bytes::from_static(b"abc")).await?;
    assert!(harness.publications().cancel(&publication.id).await?);
    assert!(
        harness.publications().list().await?.iter().all(|p| p.status != PublicationStatus::Committed),
        "no publication is committed"
    );
    assert_eq!(
        harness.publications().append_content(&publication.id, 3, Bytes::from_static(b"def")).await?,
        AppendContentResult::NotReceiving
    );
    harness.engine.shutdown().await;
    Ok(())
}
