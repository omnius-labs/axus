use std::{path::PathBuf, sync::Arc};

use crate::{
    model::{LibraryEntry, LibraryEntryKind, LibraryRoot},
    prelude::*,
};

use self::path::RootPath;

mod path;

/// A regular file chosen under a Library root, with what the publisher checks again before it reads the file.
pub(crate) struct LibrarySource {
    pub path: PathBuf,
    pub file_name: String,
    pub size: i64,
    pub modified_at: i64,
}

/// The configured roots a publication may read, and the containment rules over them.
///
/// A caller names a root by its identifier and a path relative to it. The engine resolves the host path and never returns it.
#[derive(Clone)]
pub struct LibraryService {
    roots: Arc<Vec<RootPath>>,
}

impl LibraryService {
    /// Canonicalizes every configured root. A path that does not exist or is not a directory fails the start.
    pub(crate) async fn open(configured: &[PathBuf]) -> Result<Self> {
        let mut roots = Vec::new();
        for path in configured {
            roots.push(RootPath::open(path).await?);
        }
        Ok(Self { roots: Arc::new(roots) })
    }

    pub fn roots(&self) -> Vec<LibraryRoot> {
        self.roots.iter().map(RootPath::public).collect()
    }

    /// Lists the files and directories directly under a path of a root, ordered by name.
    ///
    /// Entries that are neither a regular file nor a directory, and names that are not UTF-8, are left out.
    pub async fn entries(&self, root_id: &str, relative: &str) -> Result<Vec<LibraryEntry>> {
        let root = self.root(root_id)?;
        let directory = root.resolve(relative).await?;
        if !tokio::fs::metadata(&directory).await?.is_dir() {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library path is not a directory"));
        }
        let mut entries = Vec::new();
        let mut reader = tokio::fs::read_dir(&directory).await?;
        while let Some(entry) = reader.next_entry().await? {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            // A link in the listing is judged by the entry it points to, so one that leaves the root is not offered as a source.
            let Ok(canonical) = tokio::fs::canonicalize(entry.path()).await else {
                continue;
            };
            if !root.contains(&canonical) {
                continue;
            }
            let metadata = tokio::fs::metadata(&canonical).await?;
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

    /// Resolves a regular file under a root for a publication.
    pub(crate) async fn source(&self, root_id: &str, relative: &str) -> Result<LibrarySource> {
        let root = self.root(root_id)?;
        let path = root.resolve(relative).await?;
        let metadata = tokio::fs::metadata(&path).await?;
        if !metadata.is_file() {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library path is not a regular file"));
        }
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| Error::new(ErrorKind::InvalidFormat).with_message("the library file name is not UTF-8"))?
            .to_string();
        let modified_at = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs() as i64 * 1_000_000_000 + i64::from(duration.subsec_nanos()))
            .unwrap_or(0);
        Ok(LibrarySource {
            path,
            file_name,
            size: i64::try_from(metadata.len()).unwrap_or(i64::MAX),
            modified_at,
        })
    }

    fn root(&self, id: &str) -> Result<&RootPath> {
        self.roots
            .iter()
            .find(|root| root.id() == id)
            .ok_or_else(|| Error::new(ErrorKind::NotFound).with_message("no such library root"))
    }
}

#[cfg(test)]
mod tests;
