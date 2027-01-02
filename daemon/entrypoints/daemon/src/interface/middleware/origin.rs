use axum::{
    extract::Request,
    http::{Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse as _, Response},
};

use omnius_axus_interface::models;

use crate::interface::{error::ApiError, session::SessionCredentials};

/// Rejects a write that another site made the browser send with the session cookie.
pub struct OriginCheck;

impl OriginCheck {
    /// Runs inside [`SessionCheck`](super::auth::SessionCheck), which leaves the accepted credentials in the request.
    pub async fn middleware(request: Request, next: Next) -> Response {
        let by_cookie = request.extensions().get::<SessionCredentials>().is_some_and(SessionCredentials::is_cookie);
        if by_cookie && !matches!(*request.method(), Method::GET | Method::HEAD) {
            let host = request.headers().get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
            let origin = request.headers().get(header::ORIGIN).and_then(|value| value.to_str().ok());
            if origin != Some(format!("http://{host}").as_str()) {
                return ApiError::new(StatusCode::FORBIDDEN, models::ErrorKind::Forbidden, "the origin of the request is not the daemon").into_response();
            }
        }
        next.run(request).await
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use http::{Request, StatusCode, header::CONTENT_TYPE};
    use serde_json::json;
    use testresult::TestResult;

    use crate::interface::test_support::TestDaemon;

    #[tokio::test]
    async fn a_cookie_request_from_another_origin_is_forbidden() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let cookie = daemon.cookie.clone().unwrap();
        let body = serde_json::to_vec(&json!({"fileName": "a.bin", "size": 1}))?;
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/published-files")
            .header("host", "localhost")
            .header(http::header::COOKIE, &cookie)
            .header(http::header::ORIGIN, "http://evil.example")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body.clone()))?;
        assert_eq!(daemon.send_raw(request).await?.status(), StatusCode::FORBIDDEN);
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/published-files")
            .header("host", "localhost")
            .header(http::header::COOKIE, &cookie)
            .header(http::header::ORIGIN, "http://localhost")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body))?;
        assert_eq!(daemon.send_raw(request).await?.status(), StatusCode::ACCEPTED);
        daemon.stop().await;
        Ok(())
    }
}
