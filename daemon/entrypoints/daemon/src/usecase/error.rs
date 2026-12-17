/// Why a workflow refused or failed, without the HTTP status the interface will choose for it.
#[derive(Debug)]
pub enum UsecaseError {
    Invalid(String),
    NotFound(String),
    Conflict(String),
    TooLarge(String),
    Internal(String),
    Daemon(crate::error::Error),
    Engine(omnius_axus_engine::Error),
    Io(std::io::Error),
}

impl From<crate::error::Error> for UsecaseError {
    fn from(error: crate::error::Error) -> Self {
        Self::Daemon(error)
    }
}

impl From<omnius_axus_engine::Error> for UsecaseError {
    fn from(error: omnius_axus_engine::Error) -> Self {
        Self::Engine(error)
    }
}

impl From<std::io::Error> for UsecaseError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
