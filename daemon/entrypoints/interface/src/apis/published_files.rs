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
pub enum CancelPublishedFileResponse {
    /// The published file state after the request.
    Status200_ThePublishedFileStateAfterTheRequest(models::PublishedFile),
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
pub enum CreatePublishedFileResponse {
    /// The published file is ready to receive content.
    Status202_ThePublishedFileIsReadyToReceiveContent(models::PublishedFile),
    /// The request is malformed.
    Status400_TheRequestIsMalformed(models::ErrorResponse),
    /// The request conflicts with the current state.
    Status409_TheRequestConflictsWithTheCurrentState(models::ErrorResponse),
    /// The content is over the declared or configured size.
    Status413_TheContentIsOverTheDeclaredOrConfiguredSize(models::ErrorResponse),
    /// The destination has insufficient space.
    Status507_TheDestinationHasInsufficientSpace(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum DeletePublishedFileResponse {
    /// The published file is gone.
    Status204_ThePublishedFileIsGone,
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
pub enum GetPublishedFileResponse {
    /// Published file state.
    Status200_PublishedFileState(models::PublishedFile),
    /// The resource does not exist.
    Status404_TheResourceDoesNotExist(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum ListPublishedFilesResponse {
    /// Known published files.
    Status200_KnownPublishedFiles(models::PublishedFileList),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum WritePublishedFileContentResponse {
    /// The content was accepted.
    Status200_TheContentWasAccepted(models::PublishedFile),
    /// The request is malformed.
    Status400_TheRequestIsMalformed(models::ErrorResponse),
    /// The resource does not exist.
    Status404_TheResourceDoesNotExist(models::ErrorResponse),
    /// The request conflicts with the current state.
    Status409_TheRequestConflictsWithTheCurrentState(models::ErrorResponse),
    /// The content is over the declared or configured size.
    Status413_TheContentIsOverTheDeclaredOrConfiguredSize(models::ErrorResponse),
    /// The destination has insufficient space.
    Status507_TheDestinationHasInsufficientSpace(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

/// PublishedFiles
#[async_trait]
#[allow(clippy::ptr_arg)]
pub trait PublishedFiles<E: std::fmt::Debug + Send + Sync + 'static = ()>: super::ErrorHandler<E> {
    /// Cancel a published file.
    ///
    /// CancelPublishedFile - POST /api/v1/published-files/{publishedFileId}/cancel
    async fn cancel_published_file(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::CancelPublishedFilePathParams,
    ) -> Result<CancelPublishedFileResponse, E>;

    /// Declare a file to publish and start receiving its content.
    ///
    /// CreatePublishedFile - POST /api/v1/published-files
    async fn create_published_file(&self, method: &Method, host: &Host, cookies: &CookieJar, body: &models::CreatePublishedFileRequest) -> Result<CreatePublishedFileResponse, E>;

    /// Remove a published file.
    ///
    /// DeletePublishedFile - DELETE /api/v1/published-files/{publishedFileId}
    async fn delete_published_file(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::DeletePublishedFilePathParams,
    ) -> Result<DeletePublishedFileResponse, E>;

    /// Get a published file.
    ///
    /// GetPublishedFile - GET /api/v1/published-files/{publishedFileId}
    async fn get_published_file(&self, method: &Method, host: &Host, cookies: &CookieJar, path_params: &models::GetPublishedFilePathParams) -> Result<GetPublishedFileResponse, E>;

    /// List published files.
    ///
    /// ListPublishedFiles - GET /api/v1/published-files
    async fn list_published_files(&self, method: &Method, host: &Host, cookies: &CookieJar) -> Result<ListPublishedFilesResponse, E>;

    /// Append content at the received offset.
    ///
    /// WritePublishedFileContent - PUT /api/v1/published-files/{publishedFileId}/content
    async fn write_published_file_content(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        header_params: &models::WritePublishedFileContentHeaderParams,
        path_params: &models::WritePublishedFileContentPathParams,
        body: &Bytes,
    ) -> Result<WritePublishedFileContentResponse, E>;
}
