use tempfile::TempDir;

use std::str::FromStr as _;

use omnius_axus_engine::{
    model::NodeProfile,
    service::{AxusService, AxusServiceOption},
};
use omnius_core_omnikit::model::omni_addr::OmniAddr;

use crate::{config::DaemonConfig, library::LibraryRoots, owner::OwnerStore, prelude::*};

pub struct DaemonState {
    pub conf: DaemonConfig,
    axus_service: AxusService,
    owner: OwnerStore,
    library: LibraryRoots,
    #[allow(unused)]
    temp_dir: TempDir,
}

impl DaemonState {
    pub async fn new(conf: DaemonConfig) -> Result<Self> {
        let advertise_addrs = conf
            .p2p
            .advertise_addrs
            .iter()
            .map(OmniAddr::from_host_and_port_str)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let bootstrap_node_profiles = conf
            .p2p
            .bootstrap_nodes
            .iter()
            .map(|uri| NodeProfile::from_str(uri))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let option = AxusServiceOption {
            bootstrap_node_profiles,
            advertise_addrs,
            use_upnp: conf.p2p.use_upnp,
            ..Default::default()
        };
        Self::build(conf, option).await
    }

    /// Opens the state with an option that does not come from the configuration alone.
    pub(crate) async fn build(conf: DaemonConfig, option: AxusServiceOption) -> Result<Self> {
        let state_dir = conf.core.state_dir.clone();
        tokio::fs::create_dir_all(&state_dir).await?;
        tokio::fs::create_dir_all(state_dir.join("uploads")).await?;
        tokio::fs::create_dir_all(&conf.storage.download_dir).await?;

        let temp_dir = TempDir::new()?;
        let owner = OwnerStore::open(&state_dir.join("owner")).await?;
        let library = LibraryRoots::open(&conf.storage.library_roots).await?;
        let axus_service = AxusService::new(&state_dir, &conf.p2p.listen_addr, temp_dir.path(), option).await?;

        Ok(Self {
            conf,
            axus_service,
            owner,
            library,
            temp_dir,
        })
    }

    pub async fn shutdown(&self) {
        self.axus_service.shutdown().await;
    }

    pub fn service(&self) -> &AxusService {
        &self.axus_service
    }

    pub fn owner(&self) -> &OwnerStore {
        &self.owner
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
    async fn a_valid_configuration_starts_and_shuts_down() -> TestResult {
        let dir = tempfile::tempdir()?;
        let state = DaemonState::new(config(dir.path())).await?;
        state.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn an_invalid_p2p_configuration_does_not_start() -> TestResult {
        for (listen_addr, bootstrap_nodes) in [("not-an-addr", vec![]), ("127.0.0.1:0", vec!["axus:node/not-a-node-profile".to_string()])] {
            let dir = tempfile::tempdir()?;
            let mut conf = config(dir.path());
            conf.p2p.listen_addr = listen_addr.to_string();
            conf.p2p.bootstrap_nodes = bootstrap_nodes.clone();
            assert!(DaemonState::new(conf).await.is_err(), "{listen_addr} {bootstrap_nodes:?}");
        }
        Ok(())
    }
}
