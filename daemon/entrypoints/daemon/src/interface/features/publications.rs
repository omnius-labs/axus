use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    Json,
    extract::{Path, Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use axum_extra::extract::CookieJar;
use bytes::Bytes;
use futures_util::StreamExt as _;
use headers::Host;
use omnius_core_base::error::OmniError as _;

use omnius_axus_engine::{
    ErrorKind as EngineErrorKind,
    model::{AppendContentResult, Publication, PublicationRemoveResult, PublicationStatus},
};
use omnius_axus_interface::{apis::publications as publications_api, models};

use crate::{
    interface::{
        error::{ApiError, impl_from_api_error},
        server::ApiServer,
    },
    state::DaemonState,
};

impl_from_api_error!(publications_api::CreatePublicationResponse {
    StatusCode::BAD_REQUEST => Status400_TheRequestIsMalformed,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
    StatusCode::PAYLOAD_TOO_LARGE => Status413_TheContentIsOverTheDeclaredOrConfiguredSize,
    StatusCode::INSUFFICIENT_STORAGE => Status507_TheDestinationHasInsufficientSpace,
});
impl_from_api_error!(publications_api::ListPublicationsResponse {});
impl_from_api_error!(publications_api::GetPublicationResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
});
impl_from_api_error!(publications_api::CancelPublicationResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});
impl_from_api_error!(publications_api::DeletePublicationResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});
/// Where the bytes of a new publication come from, as the request declares it.
enum PublicationSource {
    /// A declared upload that a client sends in chunks afterwards.
    Upload { file_name: String, size: i64 },
    /// A regular file under a configured Library root, read in place.
    Library { root_id: String, path: String },
}

pub struct PublicationModel;

impl PublicationModel {
    pub fn from_engine(publication: Publication) -> models::Publication {
        let status = match publication.status {
            PublicationStatus::Receiving => models::PublicationStatus::Receiving,
            PublicationStatus::Pending => models::PublicationStatus::Pending,
            PublicationStatus::Processing => models::PublicationStatus::Processing,
            PublicationStatus::Committed => models::PublicationStatus::Committed,
            PublicationStatus::Failed => models::PublicationStatus::Failed,
            PublicationStatus::Canceled => models::PublicationStatus::Canceled,
        };
        let mut model = models::Publication::new(
            publication.id,
            publication.file_name,
            publication.size,
            publication.received_bytes,
            status,
            publication.created_at,
            publication.updated_at,
        );
        model.root_hash = publication.root_hash.map(|hash| hash.to_string());
        model.failed_reason = publication.failed_reason;
        model
    }

    /// A source that does not exist is a fault of the request body, and the operation has no 404 response.
    fn creation_error(error: omnius_axus_engine::Error) -> ApiError {
        match error.kind() {
            EngineErrorKind::NotFound => ApiError::invalid_request(error.message().unwrap_or("no such source").to_string()),
            _ => error.into(),
        }
    }

    /// Reads the publication source from the request, answering what the client left out.
    fn source_of(body: &models::CreatePublicationRequest) -> std::result::Result<PublicationSource, ApiError> {
        let source = body.source.as_ref();
        if source.is_some_and(|source| source.kind == "library") {
            let root_id = source
                .and_then(|source| source.root_id.as_deref())
                .ok_or_else(|| ApiError::invalid_request("rootId is required for a library source"))?;
            let path = source.and_then(|source| source.path.as_deref()).unwrap_or_default();
            return Ok(PublicationSource::Library {
                root_id: root_id.to_string(),
                path: path.to_string(),
            });
        }
        let file_name = body.file_name.as_deref().ok_or_else(|| ApiError::invalid_request("fileName is required"))?;
        let size = body.size.ok_or_else(|| ApiError::invalid_request("size is required"))?;
        Ok(PublicationSource::Upload {
            file_name: file_name.to_string(),
            size,
        })
    }
}

#[allow(unused_variables)]
#[async_trait]
impl publications_api::Publications for ApiServer {
    async fn create_publication(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        body: &models::CreatePublicationRequest,
    ) -> std::result::Result<publications_api::CreatePublicationResponse, ()> {
        let result: std::result::Result<models::Publication, ApiError> = async {
            let publications = self.state.engine().publications();
            let publication = match PublicationModel::source_of(body)? {
                PublicationSource::Library { root_id, path } => publications.create_from_library(&root_id, &path).await,
                PublicationSource::Upload { file_name, size } => publications.create_upload(&file_name, size).await,
            }
            .map_err(PublicationModel::creation_error)?;
            Ok(PublicationModel::from_engine(publication))
        }
        .await;
        Ok(match result {
            Ok(publication) => publications_api::CreatePublicationResponse::Status202_ThePublicationIsReadyToReceiveContent(publication),
            Err(error) => error.into(),
        })
    }

    async fn list_publications(&self, method: &Method, host: &Host, cookies: &CookieJar) -> std::result::Result<publications_api::ListPublicationsResponse, ()> {
        match self.state.engine().publications().list().await {
            Ok(publications) => Ok(publications_api::ListPublicationsResponse::Status200_KnownPublications(models::PublicationList::new(
                publications.into_iter().map(PublicationModel::from_engine).collect(),
            ))),
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }

    async fn get_publication(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::GetPublicationPathParams,
    ) -> std::result::Result<publications_api::GetPublicationResponse, ()> {
        match self.state.engine().publications().get(&path_params.publication_id).await {
            Ok(Some(publication)) => Ok(publications_api::GetPublicationResponse::Status200_PublicationState(PublicationModel::from_engine(
                publication,
            ))),
            Ok(None) => Ok(ApiError::not_found("no such publication").into()),
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }

    async fn cancel_publication(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::CancelPublicationPathParams,
    ) -> std::result::Result<publications_api::CancelPublicationResponse, ()> {
        let id = &path_params.publication_id;
        let result = async {
            let Some(current) = self.state.engine().publications().get(id).await? else {
                return Err(ApiError::not_found("no such publication"));
            };
            if matches!(current.status, PublicationStatus::Committed) {
                return Err(ApiError::conflict("the publication is already committed"));
            }
            self.state.engine().publications().cancel(id).await?;
            let updated = self.state.engine().publications().get(id).await?.unwrap_or(current);
            Ok(PublicationModel::from_engine(updated))
        }
        .await;
        Ok(match result {
            Ok(publication) => publications_api::CancelPublicationResponse::Status200_ThePublicationStateAfterTheRequest(publication),
            Err(error) => error.into(),
        })
    }

    async fn delete_publication(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::DeletePublicationPathParams,
    ) -> std::result::Result<publications_api::DeletePublicationResponse, ()> {
        match self.state.engine().publications().remove(&path_params.publication_id).await {
            Ok(PublicationRemoveResult::Removed) => Ok(publications_api::DeletePublicationResponse::Status204_ThePublicationIsGone),
            Ok(PublicationRemoveResult::Active) => Ok(ApiError::conflict("cancel the publication first").into()),
            Ok(PublicationRemoveResult::NotFound) => Ok(ApiError::not_found("no such publication").into()),
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }

    async fn write_publication_content(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        header_params: &models::WritePublicationContentHeaderParams,
        path_params: &models::WritePublicationContentPathParams,
        body: &Bytes,
    ) -> std::result::Result<publications_api::WritePublicationContentResponse, ()> {
        Err(())
    }
}

struct ContentRange {
    start: i64,
    end: i64,
}

impl ContentRange {
    fn parse(value: &str) -> std::result::Result<Self, ApiError> {
        let value = value
            .strip_prefix("bytes ")
            .ok_or_else(|| ApiError::invalid_request("Content-Range must start with `bytes `"))?;
        let (range, _size) = value.split_once('/').ok_or_else(|| ApiError::invalid_request("Content-Range must carry the total size"))?;
        let (start, end) = range.split_once('-').ok_or_else(|| ApiError::invalid_request("Content-Range must carry a range"))?;
        let start = start.parse::<i64>().map_err(|_| ApiError::invalid_request("Content-Range start is invalid"))?;
        let end = end.parse::<i64>().map_err(|_| ApiError::invalid_request("Content-Range end is invalid"))?;
        if start < 0 || end < start {
            return Err(ApiError::invalid_request("Content-Range is invalid"));
        }
        Ok(Self { start, end })
    }
}

/// The handwritten route that receives publication bytes, since the generated router cannot stream a large body.
pub struct PublicationContent;

impl PublicationContent {
    const MAX_CHUNK_BYTES: usize = 64 * 1024 * 1024;

    pub async fn put(State(state): State<Arc<DaemonState>>, Path(id): Path<String>, headers: HeaderMap, request: Request) -> Response {
        match Self::put_inner(&state, &id, &headers, request).await {
            Ok(publication) => (StatusCode::OK, Json(PublicationModel::from_engine(publication))).into_response(),
            Err(error) => error.into_response(),
        }
    }

    async fn put_inner(state: &DaemonState, id: &str, headers: &HeaderMap, request: Request) -> std::result::Result<Publication, ApiError> {
        let range = headers
            .get("content-range")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| ApiError::invalid_request("Content-Range is required"))?;
        let range = ContentRange::parse(range)?;
        let Some(current) = state.engine().publications().get(id).await? else {
            return Err(ApiError::not_found("no such publication"));
        };
        if current.status != PublicationStatus::Receiving {
            return Err(ApiError::conflict("the publication is not receiving content"));
        }

        let mut offset = range.start;
        let mut stream = request.into_body().into_data_stream();
        let mut total = 0_i64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| ApiError::invalid_request(format!("the body could not be read: {error}")))?;
            if chunk.len() > Self::MAX_CHUNK_BYTES {
                return Err(ApiError::payload_too_large("a chunk is too large"));
            }
            total += i64::try_from(chunk.len()).unwrap_or(i64::MAX);
            if total > range.end - range.start + 1 {
                return Err(ApiError::payload_too_large("the body is longer than Content-Range"));
            }
            let result = state.engine().publications().append_content(id, offset, chunk).await?;
            match result {
                AppendContentResult::Accepted { received_bytes } => offset = received_bytes,
                AppendContentResult::OffsetMismatch { received_bytes } => {
                    return Err(ApiError::conflict("the offset does not match the received offset").with_received_bytes(received_bytes));
                }
                AppendContentResult::TooLarge { size } => {
                    return Err(ApiError::payload_too_large(format!("the content is over the declared size {size}")));
                }
                AppendContentResult::NotReceiving => {
                    return Err(ApiError::conflict("the publication is not receiving content"));
                }
            }
        }
        if total != range.end - range.start + 1 {
            return Err(ApiError::invalid_request("the body is shorter than Content-Range"));
        }
        let Some(publication) = state.engine().publications().get(id).await? else {
            return Err(ApiError::not_found("no such publication"));
        };
        Ok(publication)
    }
}
