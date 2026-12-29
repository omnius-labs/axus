mod base;
mod core;
mod error;
mod generated;
pub mod model;
mod prelude;
mod protocol;
mod result;
pub mod service;

pub use base::storage::timestamp::StoredTimestamp;
pub use error::{Error, ErrorKind};
pub use result::Result;

#[cfg(test)]
mod test_support;
