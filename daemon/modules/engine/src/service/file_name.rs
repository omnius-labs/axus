use crate::prelude::*;

/// A name from a caller, used as one path component under a directory the engine chose.
pub(crate) struct FileName;

impl FileName {
    /// The longest name that common file systems accept.
    pub const MAX_BYTES: usize = 255;

    /// Accepts a single normal path component of at most [`Self::MAX_BYTES`] bytes.
    /// A separator, a drive prefix, `.`, `..` and an empty name are rejected.
    pub fn validate(name: &str) -> Result<()> {
        let forbidden = name.contains(['/', '\\', ':', '\0']);
        let mut components = std::path::Path::new(name).components();
        let one_component = matches!(components.next(), Some(std::path::Component::Normal(_))) && components.next().is_none();
        if forbidden || !one_component || name.len() > Self::MAX_BYTES {
            return Err(Error::new(ErrorKind::InvalidFormat).with_message("a file name must be one path component of at most 255 bytes"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_of_255_bytes_passes_and_256_fails() {
        assert!(FileName::validate(&"a".repeat(255)).is_ok());
        assert!(FileName::validate(&"a".repeat(256)).is_err());
        assert!(FileName::validate(&"あ".repeat(85)).is_ok());
        assert!(FileName::validate(&"あ".repeat(86)).is_err());
    }

    #[test]
    fn only_one_normal_component_passes() {
        for name in ["a.bin", "with space", ".hidden", "a..b"] {
            assert!(FileName::validate(name).is_ok(), "{name}");
        }
        for name in ["", ".", "..", "a/b", "a\\b", "../a", "/a", "c:a", "a\0b"] {
            assert!(FileName::validate(name).is_err(), "{name:?}");
        }
    }
}
