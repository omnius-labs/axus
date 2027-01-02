use std::path::{Component, Path};

use crate::prelude::*;

/// A name from a caller, used as one path component under a directory the configuration chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileName(String);

impl FileName {
    const MAX_BYTES: usize = 255;

    pub fn parse(name: &str) -> Result<Self> {
        let forbidden = name.contains(['/', '\\', ':', '\0']);
        let mut components = Path::new(name).components();
        let one_component = matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none();
        if forbidden || !one_component || name.len() > Self::MAX_BYTES {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("a file name must be one path component of at most 255 bytes"));
        }
        Ok(Self(name.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
