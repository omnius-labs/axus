use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse as _, Response},
};
use axum_extra::extract::CookieJar;
use headers::Host;
use serde_json::json;

use omnius_axus_interface::{apis::authentication as authentication_api, models};

use crate::{
    interface::{
        error::ApiError,
        server::ApiServer,
        session::{SessionCookie, SessionCredentials},
    },
    state::DaemonState,
};

#[allow(unused_variables)]
#[async_trait]
impl authentication_api::Authentication for ApiServer {
    /// [`AuthRoutes::setup`] answers this operation in front of the generated router.
    async fn create_owner(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        body: &models::Credentials,
    ) -> std::result::Result<authentication_api::CreateOwnerResponse, ()> {
        Err(())
    }

    /// [`AuthRoutes::login`] answers this operation in front of the generated router.
    async fn create_session(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        header_params: &models::CreateSessionHeaderParams,
        body: &models::Credentials,
    ) -> std::result::Result<authentication_api::CreateSessionResponse, ()> {
        Err(())
    }

    /// [`AuthRoutes::logout`] answers this operation in front of the generated router.
    async fn delete_session(&self, method: &Method, host: &Host, cookies: &CookieJar) -> std::result::Result<authentication_api::DeleteSessionResponse, ()> {
        Err(())
    }

    /// [`AuthRoutes::setup_status`] answers this operation in front of the generated router.
    async fn get_setup_status(&self, method: &Method, host: &Host, cookies: &CookieJar) -> std::result::Result<authentication_api::GetSetupStatusResponse, ()> {
        Err(())
    }
}

#[derive(serde::Deserialize)]
pub struct LoginBody {
    name: String,
    password: String,
}

/// The handwritten routes of the setup and the session, in front of the generated router.
pub struct AuthRoutes;

impl AuthRoutes {
    pub const SETUP_STATUS_PATH: &str = "/api/v1/setup/status";
    pub const SETUP_PATH: &str = "/api/v1/setup";
    pub const SESSION_PATH: &str = "/api/v1/auth/session";

    pub async fn setup_status(State(state): State<Arc<DaemonState>>) -> Response {
        match state.owner().initialized().await {
            Ok(initialized) => Json(json!({ "initialized": initialized })).into_response(),
            Err(error) => ApiError::internal(&error).into_response(),
        }
    }

    pub async fn setup(State(state): State<Arc<DaemonState>>, Json(body): Json<LoginBody>) -> Response {
        if body.name.is_empty() || body.password.len() < 8 {
            return ApiError::invalid_request("the owner name must not be empty and the password must have at least 8 bytes").into_response();
        }
        match state.owner().setup(&body.name, &body.password).await {
            Ok(true) => StatusCode::NO_CONTENT.into_response(),
            Ok(false) => ApiError::conflict("the owner is already registered").into_response(),
            Err(error) => ApiError::internal(&error).into_response(),
        }
    }

    pub async fn login(State(state): State<Arc<DaemonState>>, headers: HeaderMap, Json(body): Json<LoginBody>) -> Response {
        let token = match state.owner().login(&body.name, &body.password).await {
            Ok(Some(token)) => token,
            Ok(None) => return ApiError::new(StatusCode::UNAUTHORIZED, models::ErrorKind::Unauthorized, "the name or password is wrong").into_response(),
            Err(error) => return ApiError::internal(&error).into_response(),
        };
        if headers.get("x-axus-transport").and_then(|value| value.to_str().ok()) == Some("bearer") {
            return Json(json!({ "token": token })).into_response();
        }
        let cookie = SessionCookie::new(state.conf.web.insecure_cookie).issue(&token);
        (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
    }

    pub async fn logout(State(state): State<Arc<DaemonState>>, cookies: CookieJar, headers: HeaderMap) -> Response {
        if let Some(token) = SessionCredentials::from_request(&headers, &cookies).token()
            && let Err(error) = state.owner().logout(token).await
        {
            return ApiError::internal(&error).into_response();
        }
        let cookie = SessionCookie::new(state.conf.web.insecure_cookie).clear();
        (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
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
    async fn the_owner_registers_once_and_login_is_required() -> TestResult {
        let daemon = TestDaemon::start_bare(vec![], None, vec![]).await?;
        let (status, value) = daemon.request_raw_json("GET", "/api/v1/health", &json!({})).await?;
        assert_eq!(status, StatusCode::OK, "health needs no session");
        assert_eq!(value["result"], true);
        let (status, value) = daemon.request_raw_json("GET", "/api/v1/setup/status", &json!({})).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["initialized"], false);
        let (status, _) = daemon.request_raw_json("GET", "/api/v1/published-files", &json!({})).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = daemon
            .request_raw_json("POST", "/api/v1/setup", &json!({"name": "owner", "password": "password123"}))
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, value) = daemon.request_raw_json("GET", "/api/v1/setup/status", &json!({})).await?;
        assert_eq!(value["initialized"], true);
        let (status, _) = daemon
            .request_raw_json("POST", "/api/v1/setup", &json!({"name": "owner", "password": "password123"}))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        for (name, password) in [("owner", "wrong"), ("other", "password123")] {
            let (status, _) = daemon
                .request_raw_json("POST", "/api/v1/auth/session", &json!({"name": name, "password": password}))
                .await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{name} with {password}");
        }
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
        assert_eq!(daemon.send_raw(with_cookie("/api/v1/published-files")).await?.status(), StatusCode::OK);
        let logout = Request::builder()
            .method("DELETE")
            .uri("/api/v1/auth/session")
            .header("host", "localhost")
            .header(http::header::COOKIE, &cookie)
            .header(http::header::ORIGIN, "http://localhost")
            .body(Body::empty())?;
        assert_eq!(daemon.send_raw(logout).await?.status(), StatusCode::NO_CONTENT);
        assert_eq!(daemon.send_raw(with_cookie("/api/v1/published-files")).await?.status(), StatusCode::UNAUTHORIZED);
        daemon.stop().await;
        Ok(())
    }
}
