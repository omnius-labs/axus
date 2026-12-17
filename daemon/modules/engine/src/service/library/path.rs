use std::path::{Component, Path, PathBuf};

use sha3::{Digest as _, Sha3_256};

use crate::{model::LibraryRoot, prelude::*};

/// A configured root as the engine holds it: the canonical host path and the identifier derived from it.
///
/// Every path a caller names under the root goes through [`RootPath::resolve`], so listing and source selection share one containment rule.
pub(super) struct RootPath {
    id: String,
    name: String,
    path: PathBuf,
}

impl RootPath {
    /// Canonicalizes the configured path and rejects what is not a directory.
    pub async fn open(configured: &Path) -> Result<Self> {
        let canonical = tokio::fs::canonicalize(configured).await?;
        if !tokio::fs::metadata(&canonical).await?.is_dir() {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message(format!("library root {} is not a directory", canonical.display())));
        }
        let name = canonical
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| canonical.to_string_lossy().to_string());
        Ok(Self {
            id: Self::id_of(&canonical),
            name,
            path: canonical,
        })
    }

    /// The identifier is the first 16 hexadecimal digits of the SHA3-256 of the canonical path, so the same root keeps its identifier across restarts.
    pub fn id_of(canonical: &Path) -> String {
        let mut hasher = Sha3_256::new();
        hasher.update(canonical.to_string_lossy().as_bytes());
        hex::encode(hasher.finalize())[..16].to_string()
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn public(&self) -> LibraryRoot {
        LibraryRoot {
            id: self.id.clone(),
            name: self.name.clone(),
        }
    }

    /// Whether a canonical host path is the root or lies under it.
    pub fn contains(&self, canonical: &Path) -> bool {
        canonical.starts_with(&self.path)
    }

    /// Resolves a relative path under the root to the canonical host path of an existing entry.
    ///
    /// An absolute path and a `..` component are rejected before the file system is touched. A symbolic link is followed only when
    /// its target stays inside the root.
    pub async fn resolve(&self, relative: &str) -> Result<PathBuf> {
        let relative = Path::new(relative);
        if relative.is_absolute() {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library path must be relative"));
        }
        if relative.components().any(|component| !matches!(component, Component::Normal(_) | Component::CurDir)) {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library path must not contain `..`"));
        }
        let canonical = match tokio::fs::canonicalize(self.path.join(relative)).await {
            Ok(canonical) => canonical,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(Error::new(ErrorKind::NotFound).with_message("no such library path")),
            Err(error) => return Err(error.into()),
        };
        if !self.contains(&canonical) {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("the library path leaves its root"));
        }
        Ok(canonical)
    }
}
