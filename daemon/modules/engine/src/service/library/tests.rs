use std::path::Path;

use testresult::TestResult;

use crate::model::LibraryEntryKind;

use super::*;

/// Helpers shared by the Library tests.
struct Harness;

impl Harness {
    /// Builds `root/a.txt`, `root/sub/inner.bin`, an outside file and an outside directory.
    fn tree(base: &Path) -> TestResult<PathBuf> {
        let root = base.join("root");
        std::fs::create_dir_all(root.join("sub"))?;
        std::fs::write(root.join("a.txt"), b"abc")?;
        std::fs::write(root.join("sub/inner.bin"), b"inner bytes")?;
        std::fs::create_dir_all(base.join("outside"))?;
        std::fs::write(base.join("outside/secret.txt"), b"secret")?;
        Ok(root)
    }

    async fn open(root: &Path) -> Result<LibraryService> {
        LibraryService::open(&[root.to_path_buf()]).await
    }

    fn only_id(library: &LibraryService) -> String {
        library.roots().remove(0).id
    }
}

#[tokio::test]
async fn a_root_keeps_its_identifier_across_restarts_and_spellings() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = Harness::tree(dir.path())?;
    let first = Harness::only_id(&Harness::open(&root).await?);
    let second = Harness::only_id(&Harness::open(&root).await?);
    assert_eq!(first, second);
    assert_eq!(first.len(), 16);

    // A different spelling of the same directory has the same canonical path, so the same identifier.
    let spelled = root.join("sub").join("..");
    assert_eq!(Harness::only_id(&Harness::open(&spelled).await?), first);
    assert_eq!(first, RootPath::id_of(&root.canonicalize()?));
    Ok(())
}

#[test]
fn the_identifier_is_derived_from_the_canonical_path_as_before() {
    // The first 16 hexadecimal digits of the SHA3-256 of the path text, as the daemon derived them.
    assert_eq!(RootPath::id_of(Path::new("/library/root")), "8694ad9f5d93b132");
}

#[tokio::test]
async fn the_public_root_carries_an_identifier_and_a_name_but_no_host_path() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = Harness::tree(dir.path())?;
    let library = Harness::open(&root).await?;
    let roots = library.roots();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].name, "root");
    assert!(!format!("{:?}", roots[0]).contains(dir.path().to_str().unwrap()));
    Ok(())
}

#[tokio::test]
async fn a_root_that_is_missing_or_not_a_directory_fails_to_open() -> TestResult {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("file.txt");
    std::fs::write(&file, b"x")?;
    assert!(LibraryService::open(&[dir.path().join("missing")]).await.is_err());
    assert_eq!(LibraryService::open(&[file]).await.err().unwrap().kind(), &ErrorKind::InvalidFormat);
    Ok(())
}

#[tokio::test]
async fn entries_list_files_and_directories_in_name_order() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = Harness::tree(dir.path())?;
    let library = Harness::open(&root).await?;
    let id = Harness::only_id(&library);

    let entries = library.entries(&id, "").await?;
    assert_eq!(entries.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(), ["a.txt", "sub"]);
    assert_eq!(entries[0].kind, LibraryEntryKind::File);
    assert_eq!(entries[0].size, 3);
    assert_eq!(entries[1].kind, LibraryEntryKind::Directory);

    let nested = library.entries(&id, "sub").await?;
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0].name, "inner.bin");
    assert_eq!(library.entries(&id, "./sub/").await?.len(), 1);
    assert_eq!(
        library.entries(&id, "a.txt").await.unwrap_err().kind(),
        &ErrorKind::InvalidFormat,
        "a file is not a directory"
    );
    assert_eq!(library.entries("unknown", "").await.unwrap_err().kind(), &ErrorKind::NotFound);
    assert_eq!(library.entries(&id, "missing").await.unwrap_err().kind(), &ErrorKind::NotFound);
    Ok(())
}

#[tokio::test]
async fn a_nested_regular_file_is_a_source_with_its_size_and_modification_time() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = Harness::tree(dir.path())?;
    let library = Harness::open(&root).await?;
    let id = Harness::only_id(&library);

    let source = library.source(&id, "sub/inner.bin").await?;
    assert_eq!(source.path, root.canonicalize()?.join("sub/inner.bin"));
    assert_eq!(source.file_name, "inner.bin");
    assert_eq!(source.size, 11);
    assert!(source.modified_at > 0);
    Ok(())
}

#[tokio::test]
async fn absolute_paths_and_parent_components_are_rejected_before_the_file_system_is_read() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = Harness::tree(dir.path())?;
    let library = Harness::open(&root).await?;
    let id = Harness::only_id(&library);
    let absolute = dir.path().join("outside/secret.txt").to_string_lossy().to_string();

    for path in [absolute.as_str(), "/etc/passwd", "../outside/secret.txt", "sub/../../outside/secret.txt", "sub/.."] {
        assert_eq!(library.source(&id, path).await.err().unwrap().kind(), &ErrorKind::InvalidFormat, "{path}");
        assert_eq!(library.entries(&id, path).await.err().unwrap().kind(), &ErrorKind::InvalidFormat, "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn only_regular_files_are_sources() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = Harness::tree(dir.path())?;
    let library = Harness::open(&root).await?;
    let id = Harness::only_id(&library);

    assert_eq!(library.source(&id, "sub").await.err().unwrap().kind(), &ErrorKind::InvalidFormat, "a directory");
    assert_eq!(library.source(&id, "").await.err().unwrap().kind(), &ErrorKind::InvalidFormat, "the root itself");
    assert_eq!(library.source(&id, "missing.bin").await.err().unwrap().kind(), &ErrorKind::NotFound);
    assert_eq!(library.source("unknown", "a.txt").await.err().unwrap().kind(), &ErrorKind::NotFound);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_is_followed_only_when_its_target_stays_inside_the_root() -> TestResult {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir()?;
    let root = Harness::tree(dir.path())?;
    symlink(root.join("sub/inner.bin"), root.join("link-in-file"))?;
    symlink(root.join("sub"), root.join("link-in-dir"))?;
    symlink(dir.path().join("outside/secret.txt"), root.join("link-out-file"))?;
    symlink(dir.path().join("outside"), root.join("link-out-dir"))?;
    symlink(root.join("missing-target"), root.join("link-broken"))?;
    let library = Harness::open(&root).await?;
    let id = Harness::only_id(&library);

    // Links into the root resolve to the real file.
    let source = library.source(&id, "link-in-file").await?;
    assert_eq!(source.path, root.canonicalize()?.join("sub/inner.bin"));
    assert_eq!(source.file_name, "inner.bin");
    assert_eq!(library.source(&id, "link-in-dir/inner.bin").await?.size, 11);
    assert_eq!(library.entries(&id, "link-in-dir").await?.len(), 1);

    // Links out of the root are rejected for a source and for a listing, whether they name a file, a directory or something below it.
    for path in ["link-out-file", "link-out-dir", "link-out-dir/secret.txt"] {
        assert_eq!(library.source(&id, path).await.err().unwrap().kind(), &ErrorKind::InvalidFormat, "{path}");
    }
    assert_eq!(library.entries(&id, "link-out-dir").await.err().unwrap().kind(), &ErrorKind::InvalidFormat);
    assert_eq!(library.source(&id, "link-broken").await.err().unwrap().kind(), &ErrorKind::NotFound);

    // The listing offers the links that stay inside and leaves out the rest.
    let names: Vec<String> = library.entries(&id, "").await?.into_iter().map(|entry| entry.name).collect();
    assert_eq!(names, ["a.txt", "link-in-dir", "link-in-file", "sub"]);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_configured_root_may_itself_be_a_link() -> TestResult {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir()?;
    let root = Harness::tree(dir.path())?;
    let link = dir.path().join("root-link");
    symlink(&root, &link)?;
    let library = Harness::open(&link).await?;
    let id = Harness::only_id(&library);

    assert_eq!(id, Harness::only_id(&Harness::open(&root).await?), "the canonical path decides the identifier");
    assert_eq!(library.source(&id, "a.txt").await?.size, 3);
    Ok(())
}
