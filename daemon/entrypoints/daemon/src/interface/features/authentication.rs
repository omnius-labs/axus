use async_trait::async_trait;
use axum::http::Method;
use axum_extra::extract::CookieJar;
use headers::Host;

use omnius_axus_interface::{apis::authentication as authentication_api, models};

use crate::interface::server::ApiServer;

#[allow(unused_variables)]
#[async_trait]
impl authentication_api::Authentication for ApiServer {
    /// The setup routes are answered by [`SessionRoutes::setup`] and [`SessionRoutes::setup_status`] in front of the generated router.
    async fn create_owner(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        body: &models::Credentials,
    ) -> std::result::Result<authentication_api::CreateOwnerResponse, ()> {
        Err(())
    }

    /// [`SessionRoutes::login`] answers this operation in front of the generated router.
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

    /// [`SessionRoutes::logout`] answers this operation in front of the generated router.
    async fn delete_session(&self, method: &Method, host: &Host, cookies: &CookieJar) -> std::result::Result<authentication_api::DeleteSessionResponse, ()> {
        Err(())
    }

    /// [`SessionRoutes::setup_status`] answers this operation in front of the generated router.
    async fn get_setup_status(&self, method: &Method, host: &Host, cookies: &CookieJar) -> std::result::Result<authentication_api::GetSetupStatusResponse, ()> {
        Err(())
    }
}
