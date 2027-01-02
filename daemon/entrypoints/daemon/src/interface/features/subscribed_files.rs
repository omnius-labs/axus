pub mod route;

use std::str::FromStr as _;

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use axum_extra::extract::CookieJar;
use headers::Host;

use omnius_axus_engine::model::{SubscribedFile, SubscribedFileStatus};
use omnius_axus_interface::{apis::subscribed_files as subscribed_files_api, models};
use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::interface::{
    error::{ApiError, impl_from_api_error},
    file_name::FileName,
    server::ApiServer,
};

impl_from_api_error!(subscribed_files_api::CreateSubscribedFileResponse {
    StatusCode::BAD_REQUEST => Status400_TheRequestIsMalformed,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});
impl_from_api_error!(subscribed_files_api::ListSubscribedFilesResponse {});
impl_from_api_error!(subscribed_files_api::GetSubscribedFileResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
});
impl_from_api_error!(subscribed_files_api::CancelSubscribedFileResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});
impl_from_api_error!(subscribed_files_api::DeleteSubscribedFileResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});

struct SubscribedFileModel;

impl SubscribedFileModel {
    fn from_engine(subscribed_file: SubscribedFile) -> models::SubscribedFile {
        let status = match subscribed_file.status {
            SubscribedFileStatus::Downloading => models::SubscribedFileStatus::Downloading,
            SubscribedFileStatus::Decoding => models::SubscribedFileStatus::Decoding,
            SubscribedFileStatus::Finalizing => models::SubscribedFileStatus::Finalizing,
            SubscribedFileStatus::Completed => models::SubscribedFileStatus::Completed,
            SubscribedFileStatus::Failed => models::SubscribedFileStatus::Failed,
            SubscribedFileStatus::Canceled => models::SubscribedFileStatus::Canceled,
        };
        let mut model = models::SubscribedFile::new(
            subscribed_file.id,
            subscribed_file.root_hash.to_string(),
            subscribed_file.output_name,
            status,
            i64::from(subscribed_file.block_count_downloaded),
            i64::from(subscribed_file.block_count_total),
            subscribed_file.created_at,
            subscribed_file.updated_at,
        );
        model.rank = subscribed_file.rank.map(i64::from);
        model.failed_reason = subscribed_file.failed_reason;
        model
    }
}

#[allow(unused_variables)]
#[async_trait]
impl subscribed_files_api::SubscribedFiles for ApiServer {
    async fn create_subscribed_file(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        body: &models::CreateSubscribedFileRequest,
    ) -> std::result::Result<subscribed_files_api::CreateSubscribedFileResponse, ()> {
        let result: std::result::Result<models::SubscribedFile, ApiError> = async {
            FileName::validate(&body.file_name)?;
            let root_hash = OmniHash::from_str(&body.root_hash).map_err(|_| ApiError::invalid_request("the root hash is invalid"))?;
            let output_path = self.state.conf.storage.download_dir.join(&body.file_name);
            let output_path = output_path.to_str().ok_or_else(|| ApiError::invalid_request("the file name is not valid UTF-8"))?;
            let id = self.state.service().create_subscribed_file(&root_hash, output_path).await?;
            let subscribed_file = self
                .state
                .service()
                .get_subscribed_file(&id)
                .await?
                .ok_or_else(|| ApiError::internal(&"the subscribed file disappeared"))?;
            Ok(SubscribedFileModel::from_engine(subscribed_file))
        }
        .await;
        Ok(match result {
            Ok(subscribed_file) => subscribed_files_api::CreateSubscribedFileResponse::Status202_TheSubscribedFileIsFetching(subscribed_file),
            Err(error) => error.into(),
        })
    }

    async fn list_subscribed_files(&self, method: &Method, host: &Host, cookies: &CookieJar) -> std::result::Result<subscribed_files_api::ListSubscribedFilesResponse, ()> {
        match self.state.service().list_subscribed_files().await {
            Ok(subscribed_files) => Ok(subscribed_files_api::ListSubscribedFilesResponse::Status200_KnownSubscribedFiles(
                models::SubscribedFileList::new(subscribed_files.into_iter().map(SubscribedFileModel::from_engine).collect()),
            )),
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }

    async fn get_subscribed_file(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::GetSubscribedFilePathParams,
    ) -> std::result::Result<subscribed_files_api::GetSubscribedFileResponse, ()> {
        match self.state.service().get_subscribed_file(&path_params.subscribed_file_id).await {
            Ok(Some(subscribed_file)) => Ok(subscribed_files_api::GetSubscribedFileResponse::Status200_SubscribedFileState(
                SubscribedFileModel::from_engine(subscribed_file),
            )),
            Ok(None) => Ok(ApiError::not_found("no such subscribed file").into()),
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }

    async fn cancel_subscribed_file(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::CancelSubscribedFilePathParams,
    ) -> std::result::Result<subscribed_files_api::CancelSubscribedFileResponse, ()> {
        let id = &path_params.subscribed_file_id;
        let result = async {
            let Some(current) = self.state.service().get_subscribed_file(id).await? else {
                return Err(ApiError::not_found("no such subscribed file"));
            };
            if matches!(current.status, SubscribedFileStatus::Finalizing) {
                return Err(ApiError::conflict("the subscribed file is finalizing"));
            }
            self.state.service().cancel_subscribed_file(id).await?;
            let updated = self.state.service().get_subscribed_file(id).await?.unwrap_or(current);
            Ok(SubscribedFileModel::from_engine(updated))
        }
        .await;
        Ok(match result {
            Ok(subscribed_file) => subscribed_files_api::CancelSubscribedFileResponse::Status200_TheSubscribedFileStateAfterTheRequest(subscribed_file),
            Err(error) => error.into(),
        })
    }

    async fn delete_subscribed_file(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::DeleteSubscribedFilePathParams,
    ) -> std::result::Result<subscribed_files_api::DeleteSubscribedFileResponse, ()> {
        let id = &path_params.subscribed_file_id;
        let result = async {
            let Some(current) = self.state.service().get_subscribed_file(id).await? else {
                return Err(ApiError::not_found("no such subscribed file"));
            };
            if matches!(
                current.status,
                SubscribedFileStatus::Downloading | SubscribedFileStatus::Decoding | SubscribedFileStatus::Finalizing
            ) {
                return Err(ApiError::conflict("cancel the subscribed file first"));
            }
            self.state.service().remove_subscribed_file(id).await?;
            Ok(())
        }
        .await;
        Ok(match result {
            Ok(()) => subscribed_files_api::DeleteSubscribedFileResponse::Status204_TheSubscribedFileIsGone,
            Err(error) => error.into(),
        })
    }

    async fn get_subscribed_file_content(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        header_params: &models::GetSubscribedFileContentHeaderParams,
        path_params: &models::GetSubscribedFileContentPathParams,
    ) -> std::result::Result<subscribed_files_api::GetSubscribedFileContentResponse, ()> {
        Err(())
    }
}
