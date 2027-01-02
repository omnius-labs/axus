use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse as _, Response},
};
use axum_extra::extract::CookieJar;

use omnius_axus_interface::models;

use crate::{
    interface::{error::ApiError, session::SessionCredentials},
    state::DaemonState,
};

/// Lets a request pass when its path is public or its session is valid.
pub struct SessionCheck;

impl SessionCheck {
    /// Leaves the accepted [`SessionCredentials`] in the request extensions; a public request carries none.
    pub async fn middleware(State(state): State<Arc<DaemonState>>, cookies: CookieJar, mut request: Request, next: Next) -> Response {
        if Self::is_public(request.method(), request.uri().path()) {
            return next.run(request).await;
        }
        let credentials = SessionCredentials::from_request(request.headers(), &cookies);
        let Some(token) = credentials.token() else {
            return Self::unauthorized();
        };
        match state.engine.auth.authenticate(token).await {
            Ok(true) => {}
            Ok(false) => return Self::unauthorized(),
            Err(error) => return ApiError::internal(&error).into_response(),
        }
        request.extensions_mut().insert(credentials);
        next.run(request).await
    }

    fn is_public(method: &Method, path: &str) -> bool {
        matches!(path, "/api/v1/health" | "/api/v1/setup" | "/api/v1/setup/status") || (method == Method::POST && path == "/api/v1/auth/session")
    }

    fn unauthorized() -> Response {
        ApiError::new(StatusCode::UNAUTHORIZED, models::ErrorKind::Unauthorized, "a session is required").into_response()
    }
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use http::{Request, StatusCode, header::CONTENT_TYPE};
    use serde_json::{Value, json};
    use testresult::TestResult;

    use crate::interface::test_support::TestDaemon;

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
            .uri("/api/v1/published-files")
            .header("host", "localhost")
            .header(http::header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())?;
        assert_eq!(daemon.send_raw(request).await?.status(), StatusCode::OK);
        daemon.stop().await;
        Ok(())
    }
}
