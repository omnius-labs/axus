use async_trait::async_trait;
use axum::extract::*;
use axum_extra::extract::CookieJar;
use bytes::Bytes;
use headers::Host;
use http::Method;
use serde::{Deserialize, Serialize};

use crate::{models, types::*};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum CancelSubscribedFileResponse {
    /// The subscribed file state after the request.
    Status200_TheSubscribedFileStateAfterTheRequest(models::SubscribedFile),
    /// The resource does not exist.
    Status404_TheResourceDoesNotExist(models::ErrorResponse),
    /// The request conflicts with the current state.
    Status409_TheRequestConflictsWithTheCurrentState(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum CreateSubscribedFileResponse {
    /// The subscribed file is fetching.
    Status202_TheSubscribedFileIsFetching(models::SubscribedFile),
    /// The request is malformed.
    Status400_TheRequestIsMalformed(models::ErrorResponse),
    /// The request conflicts with the current state.
    Status409_TheRequestConflictsWithTheCurrentState(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum DeleteSubscribedFileResponse {
    /// The subscribed file is gone.
    Status204_TheSubscribedFileIsGone,
    /// The resource does not exist.
    Status404_TheResourceDoesNotExist(models::ErrorResponse),
    /// The request conflicts with the current state.
    Status409_TheRequestConflictsWithTheCurrentState(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum GetSubscribedFileResponse {
    /// Subscribed file state.
    Status200_SubscribedFileState(models::SubscribedFile),
    /// The resource does not exist.
    Status404_TheResourceDoesNotExist(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum GetSubscribedFileContentResponse {
    /// The whole output.
    Status200_TheWholeOutput(ByteArray),
    /// A range of the output.
    Status206_ARangeOfTheOutput(ByteArray),
    /// The output matches the request's `If-None-Match`.
    Status304_TheOutputMatchesTheRequest,
    /// The resource does not exist.
    Status404_TheResourceDoesNotExist(models::ErrorResponse),
    /// The request conflicts with the current state.
    Status409_TheRequestConflictsWithTheCurrentState(models::ErrorResponse),
    /// The requested range is outside the output.
    Status416_TheRequestedRangeIsOutsideTheOutput(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum ListSubscribedFilesResponse {
    /// Known subscribed files.
    Status200_KnownSubscribedFiles(models::SubscribedFileList),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

/// SubscribedFiles
#[async_trait]
#[allow(clippy::ptr_arg)]
pub trait SubscribedFiles<E: std::fmt::Debug + Send + Sync + 'static = ()>: super::ErrorHandler<E> {
    /// Cancel a subscribed file.
    ///
    /// CancelSubscribedFile - POST /api/v1/subscribed-files/{subscribedFileId}/cancel
    async fn cancel_subscribed_file(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::CancelSubscribedFilePathParams,
    ) -> Result<CancelSubscribedFileResponse, E>;

    /// Start fetching a file.
    ///
    /// CreateSubscribedFile - POST /api/v1/subscribed-files
    async fn create_subscribed_file(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        body: &models::CreateSubscribedFileRequest,
    ) -> Result<CreateSubscribedFileResponse, E>;

    /// Remove a subscribed file.
    ///
    /// DeleteSubscribedFile - DELETE /api/v1/subscribed-files/{subscribedFileId}
    async fn delete_subscribed_file(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::DeleteSubscribedFilePathParams,
        query_params: &models::DeleteSubscribedFileQueryParams,
    ) -> Result<DeleteSubscribedFileResponse, E>;

    /// Get a subscribed file.
    ///
    /// GetSubscribedFile - GET /api/v1/subscribed-files/{subscribedFileId}
    async fn get_subscribed_file(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::GetSubscribedFilePathParams,
    ) -> Result<GetSubscribedFileResponse, E>;

    /// Download the output.
    ///
    /// GetSubscribedFileContent - GET /api/v1/subscribed-files/{subscribedFileId}/content
    async fn get_subscribed_file_content(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        header_params: &models::GetSubscribedFileContentHeaderParams,
        path_params: &models::GetSubscribedFileContentPathParams,
    ) -> Result<GetSubscribedFileContentResponse, E>;

    /// List subscribed files.
    ///
    /// ListSubscribedFiles - GET /api/v1/subscribed-files
    async fn list_subscribed_files(&self, method: &Method, host: &Host, cookies: &CookieJar) -> Result<ListSubscribedFilesResponse, E>;
}
