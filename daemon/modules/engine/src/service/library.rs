use std::path::{Component, Path, PathBuf};

use sha3::{Digest as _, Sha3_256};

use crate::{
    model::{LibraryEntry, LibraryEntryKind, LibraryRoot},
    prelude::*,
};

/// A file of a root at the time it was resolved.
pub(super) struct LibraryFile {
    pub path: PathBuf,
    pub size: i64,
    /// Nanoseconds since the Unix epoch.
    pub modified_at: i64,
}

struct RootDirectory {
    root: LibraryRoot,
    path: PathBuf,
}

/// The configured roots files may be published from, and the containment rules over them.
pub struct LibraryService {
    roots: Vec<RootDirectory>,
}

impl LibraryService {
    pub(crate) async fn open(paths: &[PathBuf]) -> Result<Self> {
        let mut roots = Vec::new();
        for path in paths {
            let path = tokio::fs::canonicalize(path).await?;
            if !tokio::fs::metadata(&path).await?.is_dir() {
                return Err(Error::new(ErrorKind::InvalidFormat).with_message(format!("library root {} is not a directory", path.display())));
            }
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| path.to_string_lossy().to_string());
            let root = LibraryRoot { id: Self::root_id(&path), name };
            roots.push(RootDirectory { root, path });
        }
        Ok(Self { roots })
    }

    pub fn roots(&self) -> impl Iterator<Item = &LibraryRoot> {
        self.roots.iter().map(|directory| &directory.root)
    }

    fn find(&self, id: &str) -> Result<&RootDirectory> {
        self.roots
            .iter()
            .find(|directory| directory.root.id == id)
            .ok_or_else(|| Error::new(ErrorKind::NotFound).with_message("no such library root"))
    }

    pub async fn entries(&self, id: &str, relative: &str) -> Result<Vec<LibraryEntry>> {
        let root = self.find(id)?;
        let directory = self.resolve(root, relative)?;
        if !tokio::fs::metadata(&directory).await.map_err(Self::unreadable)?.is_dir() {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library path is not a directory"));
        }
        let mut entries = Vec::new();
        let mut reader = tokio::fs::read_dir(&directory).await.map_err(Self::unreadable)?;
        while let Some(entry) = reader.next_entry().await.map_err(Self::unreadable)? {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let metadata = entry.metadata().await.map_err(Self::unreadable)?;
            let kind = if metadata.is_dir() {
                LibraryEntryKind::Directory
            } else if metadata.is_file() {
                LibraryEntryKind::File
            } else {
                continue;
            };
            entries.push(LibraryEntry {
                name,
                kind,
                size: i64::try_from(metadata.len()).unwrap_or(i64::MAX),
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    /// Resolves a regular file inside a root, with the size and the modification time its content is checked against.
    pub(super) fn resolve_file(&self, id: &str, relative: &str) -> Result<LibraryFile> {
        let root = self.find(id)?;
        let path = self.resolve(root, relative)?;
        let metadata = std::fs::metadata(&path).map_err(Self::unreadable)?;
        if !metadata.is_file() {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library path is not a regular file"));
        }
        let modified_at = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs() as i64 * 1_000_000_000 + i64::from(duration.subsec_nanos()))
            .unwrap_or(0);
        Ok(LibraryFile {
            path,
            size: i64::try_from(metadata.len()).unwrap_or(i64::MAX),
            modified_at,
        })
    }

    fn resolve(&self, root: &RootDirectory, relative: &str) -> Result<PathBuf> {
        let relative = Path::new(relative);
        if relative.is_absolute() {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library path must be relative"));
        }
        if relative.components().any(|component| !matches!(component, Component::Normal(_) | Component::CurDir)) {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library path must not contain `..`"));
        }
        let joined = root.path.join(relative);
        let canonical = std::fs::canonicalize(&joined).map_err(Self::unreadable)?;
        if !canonical.starts_with(&root.path) {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library path leaves its root"));
        }
        Ok(canonical)
    }

    fn root_id(path: &Path) -> String {
        let mut hasher = Sha3_256::new();
        hasher.update(path.to_string_lossy().as_bytes());
        hex::encode(hasher.finalize())[..16].to_string()
    }

    /// A caller chose the path, so a path that cannot be read is an invalid request and not a failure of the engine.
    fn unreadable(error: std::io::Error) -> Error {
        Error::from_error(error, ErrorKind::InvalidFormat).with_message("io error")
    }
}

#[cfg(test)]
mod tests {
    use testresult::TestResult;

    use super::*;

    #[tokio::test]
    async fn a_root_lists_entries_and_rejects_escapes() -> TestResult {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("a.txt"), b"abc")?;
        std::fs::create_dir(dir.path().join("sub"))?;
        let library = LibraryService::open(&[dir.path().to_path_buf()]).await?;
        let root = &library.roots().next().unwrap();
        let entries = library.entries(&root.id, "").await?;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "a.txt");
        assert_eq!(entries[0].size, 3);
        assert_eq!(entries[1].kind, LibraryEntryKind::Directory);
        let file = library.resolve_file(&root.id, "a.txt")?;
        assert_eq!(file.path, dir.path().canonicalize()?.join("a.txt"));
        assert_eq!(file.size, 3);
        assert!(library.resolve_file(&root.id, "../a.txt").is_err());
        assert!(library.resolve_file(&root.id, "/etc/passwd").is_err());
        assert!(library.resolve_file(&root.id, "sub").is_err());
        assert!(library.entries("unknown", "").await.is_err());
        Ok(())
    }
}
