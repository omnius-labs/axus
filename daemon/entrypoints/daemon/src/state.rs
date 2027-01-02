use omnius_axus_engine::service::{
    AxusService,
    engine::{Engine, EngineConfig},
};

use crate::{config::DaemonConfig, library::LibraryRoots, prelude::*};

pub struct DaemonState {
    pub conf: DaemonConfig,
    pub engine: Engine,
    library: LibraryRoots,
}

impl DaemonState {
    pub async fn new(conf: DaemonConfig) -> Result<Self> {
        let engine_conf = conf.engine()?;
        Self::build(conf, engine_conf).await
    }

    /// Opens the state with an engine configuration that does not come from the daemon's alone.
    pub(crate) async fn build(conf: DaemonConfig, engine_conf: EngineConfig) -> Result<Self> {
        let state_dir = conf.core.state_dir.clone();
        tokio::fs::create_dir_all(&state_dir).await?;
        tokio::fs::create_dir_all(state_dir.join("uploads")).await?;
        tokio::fs::create_dir_all(&conf.storage.download_dir).await?;

        let library = LibraryRoots::open(&conf.storage.library_roots).await?;
        let engine = Engine::open(engine_conf).await?;

        Ok(Self { conf, engine, library })
    }

    pub async fn shutdown(&self) {
        self.engine.shutdown().await;
    }

    pub fn service(&self) -> &AxusService {
        &self.engine.axus_service
    }

    pub fn library(&self) -> &LibraryRoots {
        &self.library
    }

    pub fn uploads_dir(&self) -> std::path::PathBuf {
        self.conf.core.state_dir.join("uploads")
    }
}

#[cfg(test)]
mod tests {
    use testresult::TestResult;

    use crate::config::{ApiConfig, CoreConfig, LoggingConfig, P2pConfig, StorageConfig, WebConfig};

    use super::*;

    fn config(state_dir: &std::path::Path) -> DaemonConfig {
        DaemonConfig {
            core: CoreConfig {
                state_dir: state_dir.to_path_buf(),
            },
            api: ApiConfig {
                listen_addr: "127.0.0.1:0".to_string(),
                max_upload_size: 0,
            },
            p2p: P2pConfig {
                listen_addr: "127.0.0.1:0".to_string(),
                advertise_addrs: vec![],
                use_upnp: false,
                bootstrap_nodes: vec![],
            },
            logging: LoggingConfig {
                level: "info".to_string(),
                json: false,
            },
            storage: StorageConfig {
                download_dir: state_dir.join("downloads"),
                library_roots: vec![],
            },
            web: WebConfig { dir: None, insecure_cookie: true },
        }
    }

    #[tokio::test]
    async fn an_invalid_bootstrap_node_does_not_start() -> TestResult {
        let dir = tempfile::tempdir()?;
        let mut conf = config(dir.path());
        conf.p2p.bootstrap_nodes = vec!["axus:node/not-a-node-profile".to_string()];
        assert!(DaemonState::new(conf).await.is_err());
        Ok(())
    }
}
