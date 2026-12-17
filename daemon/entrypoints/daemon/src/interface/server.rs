use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use omnius_axus_interface::apis::ErrorHandler;

use crate::{
    interface::{
        error::ApiError,
        features::{publications::PublicationContent, subscriptions::SubscriptionContent},
        middleware::auth::AuthMiddleware,
        session::SessionRoutes,
        web::WebAssets,
    },
    prelude::*,
    state::DaemonState,
};

const CONTENT_PATH: &str = "/api/v1";

/// Implements the generated API traits for the daemon; each trait lives with its feature under `interface/features`.
pub struct ApiServer {
    pub(in crate::interface) state: Arc<DaemonState>,
}

impl ErrorHandler for ApiServer {}

impl ApiServer {
    fn router(state: Arc<DaemonState>) -> axum::Router {
        let generated = omnius_axus_interface::server::new(Arc::new(Self { state: state.clone() })).fallback(Self::no_route);
        let api = axum::Router::new()
            .route("/api/v1/setup/status", axum::routing::get(SessionRoutes::setup_status))
            .route("/api/v1/setup", axum::routing::post(SessionRoutes::setup))
            .route("/api/v1/auth/session", axum::routing::post(SessionRoutes::login).delete(SessionRoutes::logout))
            .route(
                &format!("{CONTENT_PATH}/publications/{{publicationId}}/content"),
                axum::routing::put(PublicationContent::put).fallback_service(generated.clone()),
            )
            .route(
                &format!("{CONTENT_PATH}/subscriptions/{{subscriptionId}}/content"),
                axum::routing::get(SubscriptionContent::get).fallback_service(generated.clone()),
            )
            .with_state(state.clone())
            .fallback_service(generated)
            .layer(axum::middleware::from_fn_with_state(state.clone(), AuthMiddleware::handle));
        match &state.conf.web.dir {
            Some(dir) => WebAssets::router(dir.clone(), api),
            None => api,
        }
    }

    pub async fn serve(state: Arc<DaemonState>, token: CancellationToken) -> Result<()> {
        if !state.conf.api.listens_only_on_loopback() {
            warn!(addr = state.conf.api.listen_addr, "the API has no TLS; limit its reach outside the daemon");
        }
        let app = Self::router(state.clone());
        let listener = tokio::net::TcpListener::bind(state.conf.api.listen_addr.clone()).await?;
        info!(addr = state.conf.api.listen_addr, "listen start");
        axum::serve(listener, app).with_graceful_shutdown(token.cancelled_owned()).await?;
        Ok(())
    }

    async fn no_route() -> ApiError {
        ApiError::not_found("no such API path")
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Duration};

    use axum::body::{Body, to_bytes};
    use bytes::Bytes;
    use http::{Request, StatusCode, header::CONTENT_TYPE};
    use omnius_axus_engine::{
        engine::EngineOption,
        model::{NodeFinderIntervals, NodeProfile},
    };
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use testresult::TestResult;
    use tower::ServiceExt as _;

    use crate::config::{ApiConfig, CoreConfig, DaemonConfig, LoggingConfig, P2pConfig, StorageConfig, WebConfig};

    use super::*;

    const WATCHDOG: Duration = Duration::from_secs(120);

    struct TestDaemon {
        _dir: TempDir,
        state: Arc<DaemonState>,
        router: axum::Router,
        cookie: Option<String>,
    }

    impl TestDaemon {
        async fn start() -> TestResult<Self> {
            Self::start_with(vec![], None, vec![]).await
        }

        async fn start_with(bootstrap_nodes: Vec<NodeProfile>, web_dir: Option<&Path>, library_roots: Vec<std::path::PathBuf>) -> TestResult<Self> {
            Self::start_limited(bootstrap_nodes, web_dir, library_roots, 0).await
        }

        /// Starts a daemon whose uploads may declare at most `max_upload_size` bytes. Zero means no limit.
        async fn start_limited(bootstrap_nodes: Vec<NodeProfile>, web_dir: Option<&Path>, library_roots: Vec<std::path::PathBuf>, max_upload_size: i64) -> TestResult<Self> {
            Self::launch(bootstrap_nodes, web_dir, library_roots, max_upload_size, None).await
        }

        /// Starts a daemon over a copy of state written by an earlier version. It does not register an owner or log in.
        async fn start_over_state(seed: &Path, library_roots: Vec<std::path::PathBuf>) -> TestResult<Self> {
            Self::launch(vec![], None, library_roots, 0, Some(seed)).await
        }

        fn copy_tree(from: &Path, to: &Path) -> TestResult<()> {
            std::fs::create_dir_all(to)?;
            for entry in std::fs::read_dir(from)? {
                let entry = entry?;
                let target = to.join(entry.file_name());
                if entry.file_type()?.is_dir() {
                    Self::copy_tree(&entry.path(), &target)?;
                } else {
                    std::fs::copy(entry.path(), target)?;
                }
            }
            Ok(())
        }

        async fn launch(
            bootstrap_nodes: Vec<NodeProfile>,
            web_dir: Option<&Path>,
            library_roots: Vec<std::path::PathBuf>,
            max_upload_size: i64,
            seed: Option<&Path>,
        ) -> TestResult<Self> {
            let dir = tempfile::tempdir()?;
            if let Some(seed) = seed {
                Self::copy_tree(seed, &dir.path().join("state"))?;
            }
            let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
            let conf = DaemonConfig {
                core: CoreConfig {
                    state_dir: dir.path().join("state"),
                },
                api: ApiConfig {
                    listen_addr: "127.0.0.1:0".to_string(),
                    max_upload_size,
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
            let option = EngineOption {
                node_finder_intervals: NodeFinderIntervals {
                    connect: Duration::from_millis(100),
                    compute: Duration::from_millis(100),
                    communicate: Duration::from_millis(500),
                    lookup: Duration::from_millis(100),
                },
                bootstrap_node_profiles: bootstrap_nodes,
                ..Default::default()
            };
            let state = Arc::new(DaemonState::for_test(conf, option).await?);
            let router = ApiServer::router(state.clone());
            let mut daemon = Self {
                _dir: dir,
                state,
                router,
                cookie: None,
            };
            if seed.is_none() {
                daemon.setup_and_login().await?;
            }
            Ok(daemon)
        }

        async fn stop(self) {
            self.state.shutdown().await;
        }

        async fn stop_for_restart(self) -> (TempDir, DaemonConfig, Option<String>) {
            self.state.shutdown().await;
            let Self { _dir, state, router, cookie } = self;
            let conf = state.conf.clone();
            // Dropping the router and the state releases the P2P port and the stores, as a process exit does.
            drop(router);
            drop(state);
            (_dir, conf, cookie)
        }

        async fn restart(dir: TempDir, conf: DaemonConfig, cookie: Option<String>) -> TestResult<Self> {
            let state = Arc::new(DaemonState::for_test(conf, EngineOption::default()).await?);
            let router = ApiServer::router(state.clone());
            Ok(Self { _dir: dir, state, router, cookie })
        }

        async fn start_bare() -> TestResult<Self> {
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
                    bootstrap_nodes: vec![],
                },
                logging: LoggingConfig {
                    level: "info".to_string(),
                    json: false,
                },
                storage: StorageConfig {
                    download_dir: dir.path().join("downloads"),
                    library_roots: vec![],
                },
                web: WebConfig { dir: None, insecure_cookie: true },
            };
            let state = Arc::new(DaemonState::for_test(conf, EngineOption::default()).await?);
            let router = ApiServer::router(state.clone());
            Ok(Self {
                _dir: dir,
                state,
                router,
                cookie: None,
            })
        }

        async fn setup_and_login(&mut self) -> TestResult<()> {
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

        async fn send(&self, mut request: Request<Body>) -> TestResult<axum::response::Response> {
            if let Some(cookie) = &self.cookie {
                request.headers_mut().insert(http::header::COOKIE, http::HeaderValue::from_str(cookie)?);
                request.headers_mut().insert(http::header::ORIGIN, http::HeaderValue::from_static("http://localhost"));
            }
            self.send_raw(request).await
        }

        async fn send_raw(&self, request: Request<Body>) -> TestResult<axum::response::Response> {
            Ok(self.router.clone().oneshot(request).await?)
        }

        async fn request_raw_json(&self, method: &str, uri: &str, body: &Value) -> TestResult<(StatusCode, Value)> {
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

        async fn request(&self, method: &str, uri: &str, body: Body) -> TestResult<(StatusCode, Bytes)> {
            let request = Request::builder().method(method).uri(uri).header("host", "localhost").body(body)?;
            let response = self.send(request).await?;
            let status = response.status();
            Ok((status, to_bytes(response.into_body(), usize::MAX).await?))
        }

        async fn request_json(&self, method: &str, uri: &str, body: &Value) -> TestResult<(StatusCode, Value)> {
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

        async fn get_json(&self, uri: &str) -> TestResult<(StatusCode, Value)> {
            let (status, bytes) = self.request("GET", uri, Body::empty()).await?;
            Ok((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
        }

        async fn create_publication(&self, name: &str, size: usize) -> TestResult<Value> {
            let (status, value) = self.request_json("POST", "/api/v1/publications", &json!({"fileName": name, "size": size})).await?;
            assert_eq!(status, StatusCode::ACCEPTED, "{value}");
            Ok(value)
        }

        async fn put_chunk(&self, id: &str, offset: usize, bytes: &[u8], total: usize) -> TestResult<axum::response::Response> {
            let end = offset + bytes.len() - 1;
            let request = Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/publications/{id}/content"))
                .header("host", "localhost")
                .header("content-range", format!("bytes {offset}-{end}/{total}"))
                .body(Body::from(bytes.to_vec()))?;
            self.send(request).await
        }

        async fn wait_status(&self, uri: &str, status: &str) -> TestResult<Value> {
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

    #[tokio::test]
    async fn health_and_an_unknown_api_path_answer() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let (status, value) = daemon.get_json("/api/v1/health").await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["result"], true);
        let (status, value) = daemon.get_json("/api/v1/unknown").await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value["kind"], "NotFound");
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn an_offset_mismatch_reports_the_received_bytes() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let publication = daemon.create_publication("a.bin", 4).await?;
        let id = publication["id"].as_str().unwrap();
        assert_eq!(publication["status"], "Receiving");
        assert_eq!(publication["receivedBytes"], 0);

        let accepted = daemon.put_chunk(id, 0, b"ab", 4).await?;
        assert_eq!(accepted.status(), StatusCode::OK);
        let value: Value = serde_json::from_slice(&to_bytes(accepted.into_body(), usize::MAX).await?)?;
        assert_eq!(value["receivedBytes"], 2);
        assert_eq!(value["status"], "Receiving");

        let rejected = daemon.put_chunk(id, 3, b"d", 4).await?;
        assert_eq!(rejected.status(), StatusCode::CONFLICT);
        let value: Value = serde_json::from_slice(&to_bytes(rejected.into_body(), usize::MAX).await?)?;
        assert_eq!(value["receivedBytes"], 2);

        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_canceled_publication_stays_until_it_is_deleted() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let publication = daemon.create_publication("b.bin", 4).await?;
        let id = publication["id"].as_str().unwrap();
        let (status, value) = daemon.request_json("POST", &format!("/api/v1/publications/{id}/cancel"), &json!({})).await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["status"], "Canceled");

        let (status, value) = daemon.get_json(&format!("/api/v1/publications/{id}")).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["status"], "Canceled");

        let (status, _) = daemon.request("DELETE", &format!("/api/v1/publications/{id}"), Body::empty()).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = daemon.get_json(&format!("/api/v1/publications/{id}")).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn two_daemons_transfer_a_file_through_the_api() -> TestResult {
        let publisher = TestDaemon::start().await?;
        let subscriber = TestDaemon::start_with(vec![publisher.state.engine().node().my_node_profile().clone()], None, vec![]).await?;
        let content: Vec<u8> = (0..3 * 1024 * 1024 + 17).map(|i: u32| (i % 251) as u8).collect();

        let publication = publisher.create_publication("movie.bin", content.len()).await?;
        let id = publication["id"].as_str().unwrap();
        let chunk = 1024 * 1024;
        for offset in (0..content.len()).step_by(chunk) {
            let end = (offset + chunk).min(content.len());
            let response = publisher.put_chunk(id, offset, &content[offset..end], content.len()).await?;
            assert_eq!(response.status(), StatusCode::OK);
        }
        let uri = format!("/api/v1/publications/{id}");
        let committed = publisher.wait_status(&uri, "Committed").await?;
        let root_hash = committed["rootHash"].as_str().unwrap();

        let (status, subscription) = subscriber
            .request_json("POST", "/api/v1/subscriptions", &json!({"rootHash": root_hash, "fileName": "movie.bin"}))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{subscription}");
        let id = subscription["id"].as_str().unwrap();
        let uri = format!("/api/v1/subscriptions/{id}");
        subscriber.wait_status(&uri, "Completed").await?;

        let (status, downloaded) = subscriber.request("GET", &format!("{uri}/content"), Body::empty()).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(downloaded.as_ref(), content.as_slice());

        let request = Request::builder()
            .uri(format!("{uri}/content"))
            .header("host", "localhost")
            .header("range", "bytes=10-19")
            .body(Body::empty())?;
        let response = subscriber.send(request).await?;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()["content-type"], "application/octet-stream");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert!(response.headers()["content-disposition"].to_str()?.starts_with("attachment"));
        let range = to_bytes(response.into_body(), usize::MAX).await?;
        assert_eq!(range.as_ref(), &content[10..20]);

        subscriber.stop().await;
        publisher.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn static_serving_falls_back_to_index() -> TestResult {
        let web = tempfile::tempdir()?;
        std::fs::write(web.path().join("index.html"), b"<html>axus</html>")?;
        let daemon = TestDaemon::start_with(vec![], Some(web.path()), vec![]).await?;
        let (status, body) = daemon.request("GET", "/publications/1", Body::empty()).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), b"<html>axus</html>");
        let (status, value) = daemon.get_json("/api/v1/unknown").await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value["kind"], "NotFound");
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn the_owner_registers_once_and_login_is_required() -> TestResult {
        let daemon = TestDaemon::start_bare().await?;
        let (status, value) = daemon.request_raw_json("GET", "/api/v1/setup/status", &json!({})).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["initialized"], false);
        let (status, _) = daemon.request_raw_json("GET", "/api/v1/publications", &json!({})).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = daemon
            .request_raw_json("POST", "/api/v1/setup", &json!({"name": "owner", "password": "password123"}))
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = daemon
            .request_raw_json("POST", "/api/v1/setup", &json!({"name": "owner", "password": "password123"}))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = daemon
            .request_raw_json("POST", "/api/v1/auth/session", &json!({"name": "owner", "password": "wrong"}))
            .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let response = daemon
            .send_raw(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/session")
                    .header("host", "localhost")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_vec(&json!({"name": "owner", "password": "password123"}))?))?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let cookie = response.headers().get(http::header::SET_COOKIE).unwrap().to_str()?.split(';').next().unwrap().to_string();
        let with_cookie = |uri: &str| {
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("host", "localhost")
                .header(http::header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(daemon.send_raw(with_cookie("/api/v1/publications")).await?.status(), StatusCode::OK);
        let logout = Request::builder()
            .method("DELETE")
            .uri("/api/v1/auth/session")
            .header("host", "localhost")
            .header(http::header::COOKIE, &cookie)
            .header(http::header::ORIGIN, "http://localhost")
            .body(Body::empty())?;
        assert_eq!(daemon.send_raw(logout).await?.status(), StatusCode::NO_CONTENT);
        assert_eq!(daemon.send_raw(with_cookie("/api/v1/publications")).await?.status(), StatusCode::UNAUTHORIZED);
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_cookie_request_from_another_origin_is_forbidden() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let cookie = daemon.cookie.clone().unwrap();
        let body = serde_json::to_vec(&json!({"fileName": "a.bin", "size": 1}))?;
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/publications")
            .header("host", "localhost")
            .header(http::header::COOKIE, &cookie)
            .header(http::header::ORIGIN, "http://evil.example")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body.clone()))?;
        assert_eq!(daemon.send_raw(request).await?.status(), StatusCode::FORBIDDEN);
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/publications")
            .header("host", "localhost")
            .header(http::header::COOKIE, &cookie)
            .header(http::header::ORIGIN, "http://localhost")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body))?;
        assert_eq!(daemon.send_raw(request).await?.status(), StatusCode::ACCEPTED);
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_bearer_session_needs_no_cookie() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let response = daemon
            .send_raw(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/session")
                    .header("host", "localhost")
                    .header(CONTENT_TYPE, "application/json")
                    .header("x-axus-transport", "bearer")
                    .body(Body::from(serde_json::to_vec(&json!({"name": "owner", "password": "password123"}))?))?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let value: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await?)?;
        let token = value["token"].as_str().unwrap();
        let request = Request::builder()
            .method("GET")
            .uri("/api/v1/publications")
            .header("host", "localhost")
            .header(http::header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())?;
        assert_eq!(daemon.send_raw(request).await?.status(), StatusCode::OK);
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_bearer_logout_revokes_the_token() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let response = daemon
            .send_raw(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/session")
                    .header("host", "localhost")
                    .header(CONTENT_TYPE, "application/json")
                    .header("x-axus-transport", "bearer")
                    .body(Body::from(serde_json::to_vec(&json!({"name": "owner", "password": "password123"}))?))?,
            )
            .await?;
        let value: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await?)?;
        let token = value["token"].as_str().unwrap().to_string();
        let bearer = |method: &str, uri: &str| {
            Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "localhost")
                .header(http::header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(daemon.send_raw(bearer("GET", "/api/v1/publications")).await?.status(), StatusCode::OK);
        let logout = daemon.send_raw(bearer("DELETE", "/api/v1/auth/session")).await?;
        assert_eq!(logout.status(), StatusCode::NO_CONTENT);
        assert!(logout.headers()[http::header::SET_COOKIE].to_str()?.contains("Max-Age=0"));
        assert_eq!(daemon.send_raw(bearer("GET", "/api/v1/publications")).await?.status(), StatusCode::UNAUTHORIZED);
        // The cookie session of `setup_and_login` is a different session and stays valid.
        let (status, _) = daemon.get_json("/api/v1/publications").await?;
        assert_eq!(status, StatusCode::OK);
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn requests_without_a_session_are_unauthorized_on_every_protected_route() -> TestResult {
        let daemon = TestDaemon::start_bare().await?;
        for (method, uri) in [
            ("GET", "/api/v1/publications"),
            ("POST", "/api/v1/publications"),
            ("GET", "/api/v1/subscriptions"),
            ("GET", "/api/v1/library/roots"),
            ("PUT", "/api/v1/publications/x/content"),
            ("GET", "/api/v1/subscriptions/x/content"),
            ("GET", "/api/v1/unknown"),
        ] {
            let (status, value) = daemon.request_raw_json(method, uri, &json!({})).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
            assert_eq!(value["kind"], "Unauthorized");
        }
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn an_upload_and_the_session_resume_after_a_restart() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let content: Vec<u8> = (0..2 * 1024 * 1024 + 3).map(|i: u32| (i % 251) as u8).collect();
        let publication = daemon.create_publication("resume.bin", content.len()).await?;
        let id = publication["id"].as_str().unwrap().to_string();
        let split = content.len() / 2;
        assert_eq!(daemon.put_chunk(&id, 0, &content[..split], content.len()).await?.status(), StatusCode::OK);

        let (dir, conf, cookie) = daemon.stop_for_restart().await;
        let daemon = TestDaemon::restart(dir, conf, cookie).await?;

        let (status, value) = daemon.get_json(&format!("/api/v1/publications/{id}")).await?;
        assert_eq!(status, StatusCode::OK, "the session must survive the restart: {value}");
        assert_eq!(value["receivedBytes"], split);
        assert_eq!(value["status"], "Receiving");

        assert_eq!(daemon.put_chunk(&id, split, &content[split..], content.len()).await?.status(), StatusCode::OK);
        let committed = daemon.wait_status(&format!("/api/v1/publications/{id}"), "Committed").await?;
        assert!(committed["rootHash"].is_string());

        daemon.stop().await;
        Ok(())
    }

    /// The bearer token of the session stored in `tests/fixtures/pre-migration`.
    const FIXTURE_TOKEN: &str = "d37d8663f48dd8ab6075e74358fdc278bc8bccde000d6ab7487647f999ab6fc9";

    fn fixture_dir() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pre-migration")
    }

    #[tokio::test]
    async fn a_daemon_opens_the_owner_and_session_written_before_the_migration() -> TestResult {
        let library = tempfile::tempdir()?;
        std::fs::create_dir(library.path().join("sub"))?;
        std::fs::write(library.path().join("sub/note.txt"), b"in the library")?;
        let mut daemon = TestDaemon::start_over_state(&fixture_dir(), vec![library.path().to_path_buf()]).await?;

        // The owner exists, so setup is closed, and a protected route needs the stored session.
        let (status, setup) = daemon.request_raw_json("GET", "/api/v1/setup/status", &json!({})).await?;
        assert_eq!((status, &setup["initialized"]), (StatusCode::OK, &json!(true)));
        let (status, _) = daemon.get_json("/api/v1/publications").await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        daemon.cookie = Some(format!("axus_session={FIXTURE_TOKEN}"));
        let (status, _) = daemon.get_json("/api/v1/publications").await?;
        assert_eq!(status, StatusCode::OK, "the stored session is accepted");
        let (status, _) = daemon
            .request_raw_json("POST", "/api/v1/setup", &json!({"name": "other", "password": "password123"}))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);

        // The stored password still verifies, and a wrong one does not.
        let (status, _) = daemon
            .request_raw_json("POST", "/api/v1/auth/session", &json!({"name": "owner", "password": "fixture-password"}))
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = daemon
            .request_raw_json("POST", "/api/v1/auth/session", &json!({"name": "owner", "password": "wrong-password"}))
            .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // A partial upload and the session both survive a restart.
        let content: Vec<u8> = (0..4000_u32).map(|i| (i % 251) as u8).collect();
        let id = daemon.create_publication("resume.bin", content.len()).await?["id"].as_str().unwrap().to_string();
        let split = 1500;
        assert_eq!(daemon.put_chunk(&id, 0, &content[..split], content.len()).await?.status(), StatusCode::OK);
        let (dir, conf, cookie) = daemon.stop_for_restart().await;
        let daemon = TestDaemon::restart(dir, conf, cookie).await?;
        let (status, value) = daemon.get_json(&format!("/api/v1/publications/{id}")).await?;
        assert_eq!(status, StatusCode::OK, "the stored session survives the restart: {value}");
        assert_eq!(value["receivedBytes"], split);
        assert_eq!(value["status"], "Receiving");
        assert_eq!(daemon.put_chunk(&id, split, &content[split..], content.len()).await?.status(), StatusCode::OK);
        let committed = daemon.wait_status(&format!("/api/v1/publications/{id}"), "Committed").await?;
        assert!(committed["rootHash"].is_string());

        // A Library file publishes in place, with no upload and nothing staged.
        let (_, roots) = daemon.get_json("/api/v1/library/roots").await?;
        let root_id = roots["roots"][0]["id"].as_str().unwrap().to_string();
        let (status, entries) = daemon.get_json(&format!("/api/v1/library/roots/{root_id}/entries?path=sub")).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(entries["entries"][0]["name"], "note.txt");
        let (status, publication) = daemon
            .request_json(
                "POST",
                "/api/v1/publications",
                &json!({"source": {"kind": "library", "rootId": root_id, "path": "sub/note.txt"}}),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(publication["status"], "Pending", "a library file needs no content request");
        let library_id = publication["id"].as_str().unwrap();
        daemon.wait_status(&format!("/api/v1/publications/{library_id}"), "Committed").await?;
        assert_eq!(std::fs::read_dir(daemon.state.conf.core.state_dir.join("uploads"))?.count(), 0, "nothing is left staged");

        daemon.stop().await;
        Ok(())
    }

    /// Publishes `content` on one daemon and downloads it through another, returning both with the completed subscription ID.
    async fn completed_transfer(name: &str, content: &[u8]) -> TestResult<(TestDaemon, TestDaemon, String)> {
        let publisher = TestDaemon::start().await?;
        let subscriber = TestDaemon::start_with(vec![publisher.state.engine().node().my_node_profile().clone()], None, vec![]).await?;
        let publication = publisher.create_publication(name, content.len()).await?;
        let id = publication["id"].as_str().unwrap();
        assert_eq!(publisher.put_chunk(id, 0, content, content.len()).await?.status(), StatusCode::OK);
        let committed = publisher.wait_status(&format!("/api/v1/publications/{id}"), "Committed").await?;
        let (status, subscription) = subscriber
            .request_json("POST", "/api/v1/subscriptions", &json!({"rootHash": committed["rootHash"], "fileName": name}))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{subscription}");
        let id = subscription["id"].as_str().unwrap().to_string();
        subscriber.wait_status(&format!("/api/v1/subscriptions/{id}"), "Completed").await?;
        Ok((publisher, subscriber, id))
    }

    async fn body_json(response: axum::response::Response) -> TestResult<Value> {
        let bytes = to_bytes(response.into_body(), usize::MAX).await?;
        Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn malformed_upload_requests_are_rejected_with_the_contract_status() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let publication = daemon.create_publication("bad.bin", 4).await?;
        let id = publication["id"].as_str().unwrap();
        let uri = format!("/api/v1/publications/{id}/content");
        let put = |range: Option<&str>, body: &'static [u8], uri: &str| {
            let mut builder = Request::builder().method("PUT").uri(uri).header("host", "localhost");
            if let Some(range) = range {
                builder = builder.header("content-range", range);
            }
            builder.body(Body::from(body)).unwrap()
        };

        // A missing or unparsable Content-Range is a malformed request.
        for range in [None, Some("items 0-1/4"), Some("bytes 0-1"), Some("bytes a-1/4"), Some("bytes 3-1/4")] {
            let response = daemon.send(put(range, b"ab", &uri)).await?;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{range:?}");
            assert_eq!(body_json(response).await?["kind"], "InvalidRequest");
        }
        // The body must match the declared range in both directions.
        let response = daemon.send(put(Some("bytes 0-3/4"), b"ab", &uri)).await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = daemon.send(put(Some("bytes 0-0/4"), b"ab", &uri)).await?;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(body_json(response).await?["kind"], "PayloadTooLarge");
        // The two bytes accepted above are kept, so a restart from offset zero conflicts and reports them.
        let response = daemon.send(put(Some("bytes 0-4/5"), b"abcde", &uri)).await?;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(body_json(response).await?["receivedBytes"], 2);
        // Content beyond the declared publication size is too large.
        let response = daemon.send(put(Some("bytes 2-6/7"), b"cdefg", &uri)).await?;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        // Unknown publications are not found.
        let response = daemon.send(put(Some("bytes 0-1/4"), b"ab", "/api/v1/publications/missing/content")).await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(body_json(response).await?["kind"], "NotFound");
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_short_upload_keeps_the_received_bytes_and_a_canceled_upload_conflicts() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let publication = daemon.create_publication("short.bin", 4).await?;
        let id = publication["id"].as_str().unwrap();
        let uri = format!("/api/v1/publications/{id}");

        // The declared range promises four bytes but the body carries two: the accepted bytes stay.
        let request = Request::builder()
            .method("PUT")
            .uri(format!("{uri}/content"))
            .header("host", "localhost")
            .header("content-range", "bytes 0-3/4")
            .body(Body::from(b"ab".to_vec()))?;
        assert_eq!(daemon.send(request).await?.status(), StatusCode::BAD_REQUEST);
        let (_, value) = daemon.get_json(&uri).await?;
        assert_eq!(value["receivedBytes"], 2);
        assert_eq!(value["status"], "Receiving");

        // Resuming from the reported offset completes the upload.
        let accepted = daemon.put_chunk(id, 2, b"cd", 4).await?;
        assert_eq!(accepted.status(), StatusCode::OK);
        daemon.wait_status(&uri, "Committed").await?;

        // A committed publication no longer accepts content or cancellation.
        let response = daemon.put_chunk(id, 4, b"e", 5).await?;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let (status, value) = daemon.request_json("POST", &format!("{uri}/cancel"), &json!({})).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");

        let canceled = daemon.create_publication("canceled.bin", 4).await?;
        let canceled_id = canceled["id"].as_str().unwrap();
        daemon.request_json("POST", &format!("/api/v1/publications/{canceled_id}/cancel"), &json!({})).await?;
        let response = daemon.put_chunk(canceled_id, 0, b"ab", 4).await?;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let (status, _) = daemon.request("DELETE", &format!("/api/v1/publications/{id}"), Body::empty()).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = daemon.request("DELETE", "/api/v1/publications/missing", Body::empty()).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, value) = daemon.request_json("POST", "/api/v1/publications/missing/cancel", &json!({})).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn output_download_serves_full_ranged_and_revalidated_content() -> TestResult {
        let content: Vec<u8> = (0..10_000_u32).map(|i| (i % 251) as u8).collect();
        let (publisher, subscriber, id) = completed_transfer("out.bin", &content).await?;
        let uri = format!("/api/v1/subscriptions/{id}/content");
        let get = |headers: &[(&str, &str)]| {
            let mut builder = Request::builder().uri(&uri).header("host", "localhost");
            for (name, value) in headers {
                builder = builder.header(*name, *value);
            }
            builder.body(Body::empty()).unwrap()
        };

        let response = subscriber.send(get(&[])).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        assert_eq!(headers["content-length"], content.len().to_string());
        assert_eq!(headers["accept-ranges"], "bytes");
        assert_eq!(headers["content-type"], "application/octet-stream");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["content-disposition"], "attachment; filename=\"out.bin\"");
        let etag = headers["etag"].to_str()?.to_string();
        assert!(etag.starts_with('"') && etag.ends_with('"'));
        assert_eq!(to_bytes(response.into_body(), usize::MAX).await?.as_ref(), content.as_slice());

        for (range, expected, content_range) in [
            ("bytes=100-199", &content[100..200], "bytes 100-199/10000"),
            ("bytes=9990-", &content[9990..], "bytes 9990-9999/10000"),
            ("bytes=-5", &content[9995..], "bytes 9995-9999/10000"),
            ("bytes=9000-99999", &content[9000..], "bytes 9000-9999/10000"),
        ] {
            let response = subscriber.send(get(&[("range", range)])).await?;
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{range}");
            assert_eq!(response.headers()["content-range"], content_range);
            assert_eq!(response.headers()["content-length"], expected.len().to_string());
            assert_eq!(to_bytes(response.into_body(), usize::MAX).await?.as_ref(), expected);
        }
        for range in ["bytes=10000-", "bytes=5-2", "items=0-1", "bytes=-0", "bytes=x-1"] {
            let response = subscriber.send(get(&[("range", range)])).await?;
            assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE, "{range}");
            assert_eq!(body_json(response).await?["kind"], "InvalidRequest");
        }

        // A matching validator revalidates without a body; a different one returns the content.
        let response = subscriber.send(get(&[("if-none-match", &etag)])).await?;
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(response.headers()["etag"], etag.as_str());
        assert!(to_bytes(response.into_body(), usize::MAX).await?.is_empty());
        let response = subscriber.send(get(&[("if-none-match", "\"other\"")])).await?;
        assert_eq!(response.status(), StatusCode::OK);

        let (status, value) = subscriber.get_json("/api/v1/subscriptions/missing/content").await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value["kind"], "NotFound");
        subscriber.stop().await;
        publisher.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn deleting_a_subscription_keeps_the_output_unless_requested() -> TestResult {
        let content = b"delete output contract".to_vec();
        let (publisher, subscriber, id) = completed_transfer("keep.bin", &content).await?;
        let output = subscriber.state.conf.storage.download_dir.join("keep.bin");
        assert_eq!(std::fs::read(&output)?, content);

        let (status, _) = subscriber.request("DELETE", &format!("/api/v1/subscriptions/{id}"), Body::empty()).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(std::fs::read(&output)?, content, "the default deletion keeps the output");
        let (status, _) = subscriber.get_json(&format!("/api/v1/subscriptions/{id}")).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _) = subscriber
            .request("DELETE", &format!("/api/v1/subscriptions/{id}?deleteOutput=true"), Body::empty())
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "an unknown subscription is not found even with deleteOutput");
        assert!(output.exists());
        subscriber.stop().await;
        publisher.stop().await;

        let (publisher, subscriber, id) = completed_transfer("drop.bin", &content).await?;
        let output = subscriber.state.conf.storage.download_dir.join("drop.bin");
        assert!(output.exists());
        let (status, _) = subscriber
            .request("DELETE", &format!("/api/v1/subscriptions/{id}?deleteOutput=false"), Body::empty())
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(output.exists(), "deleteOutput=false keeps the output");
        subscriber.stop().await;
        publisher.stop().await;

        let (publisher, subscriber, id) = completed_transfer("gone.bin", &content).await?;
        let output = subscriber.state.conf.storage.download_dir.join("gone.bin");
        let (status, _) = subscriber
            .request("DELETE", &format!("/api/v1/subscriptions/{id}?deleteOutput=true"), Body::empty())
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!output.exists(), "deleteOutput=true removes the output");
        subscriber.stop().await;
        publisher.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn subscription_cancellation_and_deletion_report_unknown_and_active_rows() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let (status, value) = daemon.request_json("POST", "/api/v1/subscriptions/missing/cancel", &json!({})).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        let (status, _) = daemon.request("DELETE", "/api/v1/subscriptions/missing", Body::empty()).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // An unreachable root hash stays downloading until it is canceled.
        let root_hash = omnius_core_omnikit::generated::omni_hash::OmniHash {
            typ: omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType::Sha3_256,
            value: vec![7; 32],
        }
        .to_string();
        let (status, subscription) = daemon
            .request_json("POST", "/api/v1/subscriptions", &json!({"rootHash": root_hash, "fileName": "pending.bin"}))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{subscription}");
        let id = subscription["id"].as_str().unwrap();
        let uri = format!("/api/v1/subscriptions/{id}");
        let (status, value) = daemon.request("DELETE", &uri, Body::empty()).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{}", String::from_utf8_lossy(&value));
        let (status, value) = daemon.get_json(&format!("{uri}/content")).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        let (status, value) = daemon.request_json("POST", &format!("{uri}/cancel"), &json!({})).await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["status"], "Canceled");
        let (status, _) = daemon.request("DELETE", &uri, Body::empty()).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn an_output_that_cannot_be_deleted_keeps_the_subscription_until_a_retry_succeeds() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let root_hash = omnius_core_omnikit::generated::omni_hash::OmniHash {
            typ: omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType::Sha3_256,
            value: vec![9; 32],
        }
        .to_string();
        let (status, subscription) = daemon
            .request_json("POST", "/api/v1/subscriptions", &json!({"rootHash": root_hash, "fileName": "blocked.bin"}))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{subscription}");
        let id = subscription["id"].as_str().unwrap();
        let uri = format!("/api/v1/subscriptions/{id}");
        let (status, _) = daemon.request_json("POST", &format!("{uri}/cancel"), &json!({})).await?;
        assert_eq!(status, StatusCode::OK);

        // A directory at the destination cannot be removed as a file, which is a failure other than a missing file.
        let output = daemon.state.conf.storage.download_dir.join("blocked.bin");
        std::fs::create_dir_all(&output)?;
        let (status, _) = daemon.request("DELETE", &format!("{uri}?deleteOutput=true"), Body::empty()).await?;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let (status, _) = daemon.get_json(&uri).await?;
        assert_eq!(status, StatusCode::OK, "the row stays so that the request can be retried");

        std::fs::remove_dir(&output)?;
        let (status, _) = daemon.request("DELETE", &format!("{uri}?deleteOutput=true"), Body::empty()).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_library_file_publishes_without_an_upload() -> TestResult {
        let library = tempfile::tempdir()?;
        std::fs::write(library.path().join("movie.bin"), b"a library file")?;
        let daemon = TestDaemon::start_with(vec![], None, vec![library.path().to_path_buf()]).await?;

        let (status, roots) = daemon.get_json("/api/v1/library/roots").await?;
        assert_eq!(status, StatusCode::OK);
        let root_id = roots["roots"][0]["id"].as_str().unwrap();
        let (status, entries) = daemon.get_json(&format!("/api/v1/library/roots/{root_id}/entries")).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(entries["entries"][0]["name"], "movie.bin");
        assert_eq!(entries["entries"][0]["kind"], "file");

        let (status, _) = daemon
            .request_json(
                "POST",
                "/api/v1/publications",
                &json!({"source": {"kind": "library", "rootId": root_id, "path": "movie.bin"}}),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        let (status, _) = daemon
            .request_json(
                "POST",
                "/api/v1/publications",
                &json!({"source": {"kind": "library", "rootId": root_id, "path": "../movie.bin"}}),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (_, list) = daemon.get_json("/api/v1/publications").await?;
        let id = list["publications"][0]["id"].as_str().unwrap();
        let committed = daemon.wait_status(&format!("/api/v1/publications/{id}"), "Committed").await?;
        assert!(committed["rootHash"].is_string());
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_library_source_that_escapes_its_root_is_rejected() -> TestResult {
        let base = tempfile::tempdir()?;
        let library = base.path().join("library");
        std::fs::create_dir_all(library.join("sub"))?;
        std::fs::write(library.join("inside.bin"), b"inside")?;
        std::fs::write(base.path().join("secret.bin"), b"secret")?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.path().join("secret.bin"), library.join("link-out.bin"))?;
            std::os::unix::fs::symlink(library.join("inside.bin"), library.join("link-in.bin"))?;
        }
        let daemon = TestDaemon::start_with(vec![], None, vec![library.clone()]).await?;
        let (_, roots) = daemon.get_json("/api/v1/library/roots").await?;
        let root_id = roots["roots"][0]["id"].as_str().unwrap().to_string();
        assert!(!roots.to_string().contains(base.path().to_str().unwrap()), "a root never carries its host path");

        let absolute = base.path().join("secret.bin").to_string_lossy().to_string();
        let mut escapes = vec![absolute.as_str(), "../secret.bin", "sub/../../secret.bin", "sub", "missing.bin"];
        if cfg!(unix) {
            escapes.push("link-out.bin");
        }
        for path in escapes {
            let (status, _) = daemon
                .request_json("POST", "/api/v1/publications", &json!({"source": {"kind": "library", "rootId": root_id, "path": path}}))
                .await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
            // `sub` is a real directory, so only its use as a publication source is an error.
            if path != "sub" {
                let (status, _) = daemon
                    .get_json(&format!("/api/v1/library/roots/{root_id}/entries?path={}", path.replace('/', "%2F")))
                    .await?;
                assert!(status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND, "{path}: {status}");
            }
        }
        let (status, _) = daemon
            .request_json(
                "POST",
                "/api/v1/publications",
                &json!({"source": {"kind": "library", "rootId": "unknown", "path": "inside.bin"}}),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (_, list) = daemon.get_json("/api/v1/publications").await?;
        assert!(list["publications"].as_array().unwrap().is_empty(), "no rejected request created a publication");

        // A link that stays inside the root is listed and published as the file it points to.
        #[cfg(unix)]
        {
            let (_, entries) = daemon.get_json(&format!("/api/v1/library/roots/{root_id}/entries")).await?;
            let names: Vec<&str> = entries["entries"].as_array().unwrap().iter().map(|entry| entry["name"].as_str().unwrap()).collect();
            assert_eq!(names, ["inside.bin", "link-in.bin", "sub"], "the link out of the root is not offered");
            let (status, publication) = daemon
                .request_json(
                    "POST",
                    "/api/v1/publications",
                    &json!({"source": {"kind": "library", "rootId": root_id, "path": "link-in.bin"}}),
                )
                .await?;
            assert_eq!(status, StatusCode::ACCEPTED);
            assert_eq!(publication["fileName"], "inside.bin");
        }
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn an_upload_declaration_over_the_configured_limit_is_rejected() -> TestResult {
        let daemon = TestDaemon::start_limited(vec![], None, vec![], 10).await?;

        let (status, body) = daemon.request_json("POST", "/api/v1/publications", &json!({"fileName": "over.bin", "size": 11})).await?;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(body["kind"], "PayloadTooLarge");
        let (status, _) = daemon
            .request_json("POST", "/api/v1/publications", &json!({"fileName": "at-limit.bin", "size": 10}))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        let (status, _) = daemon
            .request_json("POST", "/api/v1/publications", &json!({"fileName": "negative.bin", "size": -1}))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (_, list) = daemon.get_json("/api/v1/publications").await?;
        assert_eq!(list["publications"].as_array().unwrap().len(), 1);
        daemon.stop().await;

        let unlimited = TestDaemon::start().await?;
        let (status, _) = unlimited
            .request_json("POST", "/api/v1/publications", &json!({"fileName": "huge.bin", "size": i64::MAX}))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        unlimited.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn file_names_are_checked_by_the_engine_and_never_choose_a_directory() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let hash = &omnius_core_omnikit::generated::omni_hash::OmniHash {
            typ: omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType::Sha3_256,
            value: vec![7; 32],
        }
        .to_string();
        let too_long = "a".repeat(256);

        for name in ["", "..", "../evil.bin", "a/b.bin", "/tmp/evil.bin", "a\\b.bin", too_long.as_str()] {
            let (status, _) = daemon.request_json("POST", "/api/v1/publications", &json!({"fileName": name, "size": 1})).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "publication {name:?}");
            let (status, _) = daemon.request_json("POST", "/api/v1/subscriptions", &json!({"rootHash": hash, "fileName": name})).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "subscription {name:?}");
        }
        let (status, _) = daemon
            .request_json("POST", "/api/v1/subscriptions", &json!({"rootHash": "not-a-hash", "fileName": "ok.bin"}))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, publications) = daemon.get_json("/api/v1/publications").await?;
        let (_, subscriptions) = daemon.get_json("/api/v1/subscriptions").await?;
        assert!(publications["publications"].as_array().unwrap().is_empty());
        assert!(subscriptions["subscriptions"].as_array().unwrap().is_empty());

        let (status, body) = daemon
            .request_json("POST", "/api/v1/subscriptions", &json!({"rootHash": hash, "fileName": "a".repeat(255)}))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "255 bytes pass: {body}");
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn fields_that_try_to_choose_a_location_do_not_move_the_staging_or_output_directory() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let hash = &omnius_core_omnikit::generated::omni_hash::OmniHash {
            typ: omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType::Sha3_256,
            value: vec![7; 32],
        }
        .to_string();
        let evil = daemon._dir.path().join("evil");
        let evil_text = evil.to_string_lossy().to_string();

        let (status, _) = daemon
            .request_json(
                "POST",
                "/api/v1/subscriptions",
                &json!({"rootHash": hash, "fileName": "out.bin", "outputPath": evil_text, "downloadDir": evil_text}),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "fields the contract does not define are ignored");
        let subscriptions = daemon.state.engine().subscriptions().list().await?;
        assert_eq!(subscriptions.len(), 1);
        assert_eq!(subscriptions[0].output_name, "out.bin");
        assert!(
            daemon.state.conf.storage.download_dir.is_dir(),
            "the output belongs under the configured download directory"
        );

        let (status, publication) = daemon
            .request_json(
                "POST",
                "/api/v1/publications",
                &json!({"fileName": "up.bin", "size": 4, "stagingDir": evil_text, "path": evil_text}),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = publication["id"].as_str().unwrap().to_string();
        let response = daemon.put_chunk(&id, 0, &[1, 2], 4).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let staged = std::fs::read_dir(daemon.state.conf.core.state_dir.join("uploads"))?.count();
        assert_eq!(staged, 1, "the upload is staged under the state directory");
        assert!(!evil.exists(), "nothing was created at the location a caller named");
        daemon.stop().await;
        Ok(())
    }
}
