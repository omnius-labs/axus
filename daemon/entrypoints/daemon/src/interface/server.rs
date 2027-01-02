use std::sync::Arc;

use axum::{middleware, routing};
use tokio_util::sync::CancellationToken;

use crate::{
    interface::{
        error::ApiError,
        features::{auth::AuthRoutes, published_files::route::UploadContentRoute, subscribed_files::route::DownloadContentRoute},
        middleware::{auth::SessionCheck, origin::OriginCheck},
        web::WebAssets,
    },
    prelude::*,
    state::DaemonState,
};

/// Implements the generated API traits; each feature module implements the trait of its tag.
pub struct ApiServer {
    pub(super) state: Arc<DaemonState>,
}

impl omnius_axus_interface::apis::ErrorHandler for ApiServer {}

impl ApiServer {
    pub(super) fn router(state: Arc<DaemonState>) -> axum::Router {
        let generated = omnius_axus_interface::server::new(Arc::new(Self { state: state.clone() })).fallback(Self::no_route);
        let api = axum::Router::new()
            .route(AuthRoutes::SETUP_STATUS_PATH, routing::get(AuthRoutes::setup_status))
            .route(AuthRoutes::SETUP_PATH, routing::post(AuthRoutes::setup))
            .route(AuthRoutes::SESSION_PATH, routing::post(AuthRoutes::login).delete(AuthRoutes::logout))
            .route(UploadContentRoute::PATH, routing::put(UploadContentRoute::put).fallback_service(generated.clone()))
            .route(DownloadContentRoute::PATH, routing::get(DownloadContentRoute::get).fallback_service(generated.clone()))
            .with_state(state.clone())
            .fallback_service(generated)
            // The layer added last runs first.
            .layer(middleware::from_fn(OriginCheck::middleware))
            .layer(middleware::from_fn_with_state(state.clone(), SessionCheck::middleware));
        match &state.conf.web.dir {
            Some(dir) => WebAssets::new(dir.clone()).router(api),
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
