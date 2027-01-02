use crate::interface::error::ApiError;

/// A name from a client, used as one path component under a directory the daemon chose.
pub struct FileName;

impl FileName {
    const MAX_BYTES: usize = 255;

    pub fn validate(name: &str) -> std::result::Result<(), ApiError> {
        let forbidden = name.contains(['/', '\\', ':', '\0']);
        let mut components = std::path::Path::new(name).components();
        let one_component = matches!(components.next(), Some(std::path::Component::Normal(_))) && components.next().is_none();
        if forbidden || !one_component || name.len() > Self::MAX_BYTES {
            return Err(ApiError::invalid_request("a file name must be one path component of at most 255 bytes"));
        }
        Ok(())
    }
}
