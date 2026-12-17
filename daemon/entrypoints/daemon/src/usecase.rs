//! Workflows that coordinate more than one daemon store or service.
//!
//! A use case takes transport-neutral inputs and returns engine values, leaving HTTP mapping to the interface.
//! It never depends on the interface.

pub mod create_publication;
pub mod create_subscription;
pub mod error;
pub mod file_name;
pub mod remove_subscription;

#[cfg(test)]
pub mod test_support {
    use std::path::PathBuf;

    use omnius_axus_engine::service::AxusServiceOption;
    use tempfile::TempDir;

    use crate::{config::DaemonConfig, state::DaemonState};

    /// A daemon state over a temporary directory, for calling a use case without a router.
    pub struct TestState {
        pub dir: TempDir,
        pub state: DaemonState,
    }

    impl TestState {
        pub async fn open(library_roots: Vec<PathBuf>, max_upload_size: i64) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let conf = DaemonConfig::for_test(dir.path(), library_roots, max_upload_size);
            let state = DaemonState::for_test(conf, AxusServiceOption::default()).await.unwrap();
            Self { dir, state }
        }

        pub async fn close(self) {
            self.state.shutdown().await;
        }
    }
}
