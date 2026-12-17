use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use axum_extra::extract::CookieJar;
use serde_json::json;

use crate::{
    interface::{error::ApiError, middleware::credentials::Credentials},
    state::DaemonState,
};

#[derive(serde::Deserialize)]
pub struct LoginBody {
    name: String,
    password: String,
}

/// The owner setup and session routes. They carry the session token in a cookie or, on request, a Bearer response body.
pub struct SessionRoutes;

impl SessionRoutes {
    const COOKIE_MAX_AGE: u32 = 2_592_000;

    pub async fn setup_status(State(state): State<Arc<DaemonState>>) -> Response {
        match state.engine().auth().initialized().await {
            Ok(initialized) => Json(json!({ "initialized": initialized })).into_response(),
            Err(error) => ApiError::internal(&error).into_response(),
        }
    }

    pub async fn setup(State(state): State<Arc<DaemonState>>, Json(body): Json<LoginBody>) -> Response {
        match state.engine().auth().setup(&body.name, &body.password).await {
            Ok(()) => StatusCode::NO_CONTENT.into_response(),
            Err(error) => ApiError::from(error).into_response(),
        }
    }

    pub async fn login(State(state): State<Arc<DaemonState>>, headers: HeaderMap, Json(body): Json<LoginBody>) -> Response {
        let token = match state.engine().auth().login(&body.name, &body.password).await {
            Ok(Some(token)) => token,
            Ok(None) => return ApiError::unauthorized("the name or password is wrong").into_response(),
            Err(error) => return ApiError::internal(&error).into_response(),
        };
        if headers.get("x-axus-transport").and_then(|value| value.to_str().ok()) == Some("bearer") {
            return Json(json!({ "token": token })).into_response();
        }
        let cookie = if state.conf.web.insecure_cookie {
            format!(
                "{}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
                Credentials::PLAIN_COOKIE_NAME,
                Self::COOKIE_MAX_AGE
            )
        } else {
            format!(
                "{}={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={}",
                Credentials::SECURE_COOKIE_NAME,
                Self::COOKIE_MAX_AGE
            )
        };
        (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
    }

    pub async fn logout(State(state): State<Arc<DaemonState>>, cookies: CookieJar, headers: HeaderMap) -> Response {
        if let Some(credentials) = Credentials::from_request(&headers, &cookies)
            && let Err(error) = state.engine().auth().logout(&credentials.token).await
        {
            return ApiError::internal(&error).into_response();
        }
        let cookie = if state.conf.web.insecure_cookie {
            format!("{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0", Credentials::PLAIN_COOKIE_NAME)
        } else {
            format!("{}=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0", Credentials::SECURE_COOKIE_NAME)
        };
        (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
    }
}
