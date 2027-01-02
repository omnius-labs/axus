pub mod route;

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use axum_extra::extract::CookieJar;
use bytes::Bytes;
use headers::Host;

use omnius_axus_engine::model::{PublishedFile, PublishedFileRemoveResult, PublishedFileStatus};
use omnius_axus_interface::{apis::published_files as published_files_api, models};

use crate::interface::{
    error::{ApiError, impl_from_api_error},
    file_name::FileName,
    server::ApiServer,
};

impl_from_api_error!(published_files_api::CreatePublishedFileResponse {
    StatusCode::BAD_REQUEST => Status400_TheRequestIsMalformed,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
    StatusCode::PAYLOAD_TOO_LARGE => Status413_TheContentIsOverTheDeclaredOrConfiguredSize,
    StatusCode::INSUFFICIENT_STORAGE => Status507_TheDestinationHasInsufficientSpace,
});
impl_from_api_error!(published_files_api::ListPublishedFilesResponse {});
impl_from_api_error!(published_files_api::GetPublishedFileResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
});
impl_from_api_error!(published_files_api::CancelPublishedFileResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});
impl_from_api_error!(published_files_api::DeletePublishedFileResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});

struct PublishedFileModel;

impl PublishedFileModel {
    fn from_engine(published_file: PublishedFile) -> models::PublishedFile {
        let status = match published_file.status {
            PublishedFileStatus::Receiving => models::PublishedFileStatus::Receiving,
            PublishedFileStatus::Pending => models::PublishedFileStatus::Pending,
            PublishedFileStatus::Processing => models::PublishedFileStatus::Processing,
            PublishedFileStatus::Committed => models::PublishedFileStatus::Committed,
            PublishedFileStatus::Failed => models::PublishedFileStatus::Failed,
            PublishedFileStatus::Canceled => models::PublishedFileStatus::Canceled,
        };
        let mut model = models::PublishedFile::new(
            published_file.id,
            published_file.file_name,
            published_file.size,
            published_file.received_bytes,
            status,
            published_file.created_at,
            published_file.updated_at,
        );
        model.root_hash = published_file.root_hash.map(|hash| hash.to_string());
        model.failed_reason = published_file.failed_reason;
        model
    }
}

#[allow(unused_variables)]
#[async_trait]
impl published_files_api::PublishedFiles for ApiServer {
    async fn create_published_file(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        body: &models::CreatePublishedFileRequest,
    ) -> std::result::Result<published_files_api::CreatePublishedFileResponse, ()> {
        let result: std::result::Result<models::PublishedFile, ApiError> = async {
            let source = body.source.as_ref();
            if source.is_some_and(|source| source.kind == "library") {
                let root_id = source
                    .and_then(|source| source.root_id.as_deref())
                    .ok_or_else(|| ApiError::invalid_request("rootId is required for a library source"))?;
                let relative = source.and_then(|source| source.path.as_deref()).unwrap_or_default();
                let (path, size, modified_at) = self.state.library().resolve_file(root_id, relative)?;
                let file_name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| ApiError::invalid_request("the library file name is not UTF-8"))?;
                let published_file = self
                    .state
                    .service()
                    .create_published_file_from_library(&path.to_string_lossy(), file_name, size, modified_at)
                    .await?;
                return Ok(PublishedFileModel::from_engine(published_file));
            }
            let file_name = body.file_name.as_deref().ok_or_else(|| ApiError::invalid_request("fileName is required"))?;
            let size = body.size.ok_or_else(|| ApiError::invalid_request("size is required"))?;
            FileName::validate(file_name)?;
            if size < 0 {
                return Err(ApiError::invalid_request("the declared size must not be negative"));
            }
            if self.state.conf.api.max_upload_size > 0 && size > self.state.conf.api.max_upload_size {
                return Err(ApiError::payload_too_large("the declared size is over api.max_upload_size"));
            }
            let published_file = self.state.service().create_published_file(&self.state.uploads_dir(), file_name, size).await?;
            Ok(PublishedFileModel::from_engine(published_file))
        }
        .await;
        Ok(match result {
            Ok(published_file) => published_files_api::CreatePublishedFileResponse::Status202_ThePublishedFileIsReadyToReceiveContent(published_file),
            Err(error) => error.into(),
        })
    }

    async fn list_published_files(&self, method: &Method, host: &Host, cookies: &CookieJar) -> std::result::Result<published_files_api::ListPublishedFilesResponse, ()> {
        match self.state.service().list_published_files().await {
            Ok(published_files) => Ok(published_files_api::ListPublishedFilesResponse::Status200_KnownPublishedFiles(
                models::PublishedFileList::new(published_files.into_iter().map(PublishedFileModel::from_engine).collect()),
            )),
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }

    async fn get_published_file(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::GetPublishedFilePathParams,
    ) -> std::result::Result<published_files_api::GetPublishedFileResponse, ()> {
        match self.state.service().get_published_file(&path_params.published_file_id).await {
            Ok(Some(published_file)) => Ok(published_files_api::GetPublishedFileResponse::Status200_PublishedFileState(
                PublishedFileModel::from_engine(published_file),
            )),
            Ok(None) => Ok(ApiError::not_found("no such published file").into()),
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }

    async fn cancel_published_file(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::CancelPublishedFilePathParams,
    ) -> std::result::Result<published_files_api::CancelPublishedFileResponse, ()> {
        let id = &path_params.published_file_id;
        let result = async {
            let Some(current) = self.state.service().get_published_file(id).await? else {
                return Err(ApiError::not_found("no such published file"));
            };
            if matches!(current.status, PublishedFileStatus::Committed) {
                return Err(ApiError::conflict("the published file is already committed"));
            }
            self.state.service().cancel_published_file(id).await?;
            let updated = self.state.service().get_published_file(id).await?.unwrap_or(current);
            Ok(PublishedFileModel::from_engine(updated))
        }
        .await;
        Ok(match result {
            Ok(published_file) => published_files_api::CancelPublishedFileResponse::Status200_ThePublishedFileStateAfterTheRequest(published_file),
            Err(error) => error.into(),
        })
    }

    async fn delete_published_file(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::DeletePublishedFilePathParams,
    ) -> std::result::Result<published_files_api::DeletePublishedFileResponse, ()> {
        match self.state.service().remove_published_file(&path_params.published_file_id).await {
            Ok(PublishedFileRemoveResult::Removed) => Ok(published_files_api::DeletePublishedFileResponse::Status204_ThePublishedFileIsGone),
            Ok(PublishedFileRemoveResult::Active) => Ok(ApiError::conflict("cancel the published file first").into()),
            Ok(PublishedFileRemoveResult::NotFound) => Ok(ApiError::not_found("no such published file").into()),
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }

    async fn write_published_file_content(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        header_params: &models::WritePublishedFileContentHeaderParams,
        path_params: &models::WritePublishedFileContentPathParams,
        body: &Bytes,
    ) -> std::result::Result<published_files_api::WritePublishedFileContentResponse, ()> {
        Err(())
    }
}
