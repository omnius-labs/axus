use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{Method, header},
    response::{IntoResponse, Response},
};
use axum_extra::extract::CookieJar;

use crate::{
    interface::{
        error::ApiError,
        middleware::credentials::{CredentialTransport, Credentials},
    },
    state::DaemonState,
};

/// Requires a valid owner session on every route except setup, health and login.
pub struct AuthMiddleware;

impl AuthMiddleware {
    pub async fn handle(State(state): State<Arc<DaemonState>>, cookies: CookieJar, request: Request, next: axum::middleware::Next) -> Response {
        let path = request.uri().path();
        let method = request.method().clone();
        let public = path == "/api/v1/health" || path == "/api/v1/setup" || path == "/api/v1/setup/status" || (method == Method::POST && path == "/api/v1/auth/session");
        if public {
            return next.run(request).await;
        }

        let Some(credentials) = Credentials::from_request(request.headers(), &cookies) else {
            return Self::unauthorized();
        };
        match state.engine().auth().authenticate(&credentials.token).await {
            Ok(true) => {}
            Ok(false) => return Self::unauthorized(),
            Err(error) => return ApiError::internal(&error).into_response(),
        }
        // A cookie rides along with cross-site requests, so a write must come from the daemon's own origin.
        if credentials.transport == CredentialTransport::Cookie && !matches!(method, Method::GET | Method::HEAD) {
            let host = request.headers().get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
            let origin = request.headers().get(header::ORIGIN).and_then(|value| value.to_str().ok());
            if origin != Some(format!("http://{host}").as_str()) {
                return ApiError::forbidden("the origin of the request is not the daemon").into_response();
            }
        }
        next.run(request).await
    }

    fn unauthorized() -> Response {
        ApiError::unauthorized("a session is required").into_response()
    }
}
