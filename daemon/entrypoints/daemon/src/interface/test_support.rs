use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::body::{Body, to_bytes};
use bytes::Bytes;
use http::{Request, StatusCode, header::CONTENT_TYPE};
use serde_json::{Value, json};
use tempfile::TempDir;
use testresult::TestResult;
use tower::ServiceExt as _;

use omnius_axus_engine::{
    model::NodeProfile,
    service::{AxusServiceOption, NodeFinderIntervals},
};

use crate::{
    config::{ApiConfig, CoreConfig, DaemonConfig, LoggingConfig, P2pConfig, StorageConfig, WebConfig},
    interface::server::ApiServer,
    state::DaemonState,
};

const WATCHDOG: Duration = Duration::from_secs(120);

/// A daemon behind its router, without an HTTP listener.
pub struct TestDaemon {
    _dir: TempDir,
    pub state: Arc<DaemonState>,
    router: axum::Router,
    pub cookie: Option<String>,
}

impl TestDaemon {
    pub async fn start() -> TestResult<Self> {
        Self::start_with(vec![], None, vec![]).await
    }

    pub async fn start_with(bootstrap_nodes: Vec<NodeProfile>, web_dir: Option<&Path>, library_roots: Vec<PathBuf>) -> TestResult<Self> {
        let mut daemon = Self::start_bare(bootstrap_nodes, web_dir, library_roots).await?;
        daemon.setup_and_login().await?;
        Ok(daemon)
    }

    /// A daemon that has no owner yet.
    pub async fn start_bare(bootstrap_nodes: Vec<NodeProfile>, web_dir: Option<&Path>, library_roots: Vec<PathBuf>) -> TestResult<Self> {
        let dir = tempfile::tempdir()?;
        let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let conf = DaemonConfig {
            core: CoreConfig {
                state_dir: dir.path().join("state"),
            },
            api: ApiConfig {
                listen_addr: "127.0.0.1:0".to_string(),
                max_upload_size: 0,
            },
            p2p: P2pConfig {
                listen_addr: format!("127.0.0.1:{port}"),
                advertise_addrs: vec![],
                use_upnp: false,
                bootstrap_nodes: bootstrap_nodes.iter().map(|profile| profile.to_uri()).collect::<std::result::Result<_, _>>()?,
            },
            logging: LoggingConfig {
                level: "info".to_string(),
                json: false,
            },
            storage: StorageConfig {
                download_dir: dir.path().join("downloads"),
                library_roots,
            },
            web: WebConfig {
                dir: web_dir.map(Path::to_path_buf),
                insecure_cookie: true,
            },
        };
        let option = AxusServiceOption {
            node_finder_intervals: NodeFinderIntervals {
                connect: Duration::from_millis(100),
                compute: Duration::from_millis(100),
                communicate: Duration::from_millis(500),
                lookup: Duration::from_millis(100),
            },
            bootstrap_node_profiles: bootstrap_nodes,
            ..Default::default()
        };
        let state = Arc::new(DaemonState::build(conf, option).await?);
        let router = ApiServer::router(state.clone());
        Ok(Self {
            _dir: dir,
            state,
            router,
            cookie: None,
        })
    }

    pub async fn stop(self) {
        self.state.shutdown().await;
    }

    pub async fn stop_for_restart(self) -> (TempDir, DaemonConfig, Option<String>) {
        self.state.shutdown().await;
        let Self { _dir, state, router, cookie } = self;
        let conf = state.conf.clone();
        // Dropping the router and the state releases the P2P port and the stores, as a process exit does.
        drop(router);
        drop(state);
        (_dir, conf, cookie)
    }

    pub async fn restart(dir: TempDir, conf: DaemonConfig, cookie: Option<String>) -> TestResult<Self> {
        let state = Arc::new(DaemonState::build(conf, AxusServiceOption::default()).await?);
        let router = ApiServer::router(state.clone());
        Ok(Self { _dir: dir, state, router, cookie })
    }

    pub async fn setup_and_login(&mut self) -> TestResult<()> {
        let (status, _) = self.request_raw_json("POST", "/api/v1/setup", &json!({"name": "owner", "password": "password123"})).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/auth/session")
            .header("host", "localhost")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&json!({"name": "owner", "password": "password123"}))?))?;
        let response = self.send_raw(request).await?;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let set_cookie = response.headers().get(http::header::SET_COOKIE).unwrap().to_str()?.to_string();
        self.cookie = Some(set_cookie.split(';').next().unwrap().to_string());
        Ok(())
    }

    pub async fn send(&self, mut request: Request<Body>) -> TestResult<axum::response::Response> {
        if let Some(cookie) = &self.cookie {
            request.headers_mut().insert(http::header::COOKIE, http::HeaderValue::from_str(cookie)?);
            request.headers_mut().insert(http::header::ORIGIN, http::HeaderValue::from_static("http://localhost"));
        }
        self.send_raw(request).await
    }

    pub async fn send_raw(&self, request: Request<Body>) -> TestResult<axum::response::Response> {
        Ok(self.router.clone().oneshot(request).await?)
    }

    pub async fn request_raw_json(&self, method: &str, uri: &str, body: &Value) -> TestResult<(StatusCode, Value)> {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "localhost")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(body)?))?;
        let response = self.send_raw(request).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
    }

    pub async fn request(&self, method: &str, uri: &str, body: Body) -> TestResult<(StatusCode, Bytes)> {
        let request = Request::builder().method(method).uri(uri).header("host", "localhost").body(body)?;
        let response = self.send(request).await?;
        let status = response.status();
        Ok((status, to_bytes(response.into_body(), usize::MAX).await?))
    }

    pub async fn request_json(&self, method: &str, uri: &str, body: &Value) -> TestResult<(StatusCode, Value)> {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "localhost")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(body)?))?;
        let response = self.send(request).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
    }

    pub async fn get_json(&self, uri: &str) -> TestResult<(StatusCode, Value)> {
        let (status, bytes) = self.request("GET", uri, Body::empty()).await?;
        Ok((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
    }

    pub async fn create_published_file(&self, name: &str, size: usize) -> TestResult<Value> {
        let (status, value) = self.request_json("POST", "/api/v1/published-files", &json!({"fileName": name, "size": size})).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        Ok(value)
    }

    pub async fn put_chunk(&self, id: &str, offset: usize, bytes: &[u8], total: usize) -> TestResult<axum::response::Response> {
        let end = offset + bytes.len() - 1;
        let request = Request::builder()
            .method("PUT")
            .uri(format!("/api/v1/published-files/{id}/content"))
            .header("host", "localhost")
            .header("content-range", format!("bytes {offset}-{end}/{total}"))
            .body(Body::from(bytes.to_vec()))?;
        self.send(request).await
    }

    pub async fn wait_status(&self, uri: &str, status: &str) -> TestResult<Value> {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let (_, value) = self.get_json(uri).await?;
                if value["status"] == status {
                    return TestResult::Ok(value);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?
    }
}
