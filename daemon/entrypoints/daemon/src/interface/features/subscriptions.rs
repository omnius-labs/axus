use std::{sync::Arc, time::SystemTime};

use async_trait::async_trait;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use axum_extra::extract::CookieJar;
use headers::Host;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use tokio_util::io::ReaderStream;

use omnius_axus_engine::model::{SubscribedFile, SubscribedFileStatus};
use omnius_axus_interface::{apis::subscriptions as subscriptions_api, models};

use crate::{
    interface::{
        error::{ApiError, impl_from_api_error},
        server::ApiServer,
    },
    state::DaemonState,
    usecase::{create_subscription::CreateSubscription, remove_subscription::RemoveSubscription},
};

impl_from_api_error!(subscriptions_api::CreateSubscriptionResponse {
    StatusCode::BAD_REQUEST => Status400_TheRequestIsMalformed,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});
impl_from_api_error!(subscriptions_api::ListSubscriptionsResponse {});
impl_from_api_error!(subscriptions_api::GetSubscriptionResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
});
impl_from_api_error!(subscriptions_api::CancelSubscriptionResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});
impl_from_api_error!(subscriptions_api::DeleteSubscriptionResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});

pub struct SubscriptionModel;

impl SubscriptionModel {
    pub fn from_engine(subscription: SubscribedFile) -> models::Subscription {
        let status = match subscription.status {
            SubscribedFileStatus::Downloading => models::SubscriptionStatus::Downloading,
            SubscribedFileStatus::Decoding => models::SubscriptionStatus::Decoding,
            SubscribedFileStatus::Finalizing => models::SubscriptionStatus::Finalizing,
            SubscribedFileStatus::Completed => models::SubscriptionStatus::Completed,
            SubscribedFileStatus::Failed => models::SubscriptionStatus::Failed,
            SubscribedFileStatus::Canceled => models::SubscriptionStatus::Canceled,
            SubscribedFileStatus::Unknown => models::SubscriptionStatus::Failed,
        };
        let mut model = models::Subscription::new(
            subscription.id,
            subscription.root_hash.to_string(),
            subscription.output_name,
            status,
            i64::from(subscription.block_count_downloaded),
            i64::from(subscription.block_count_total),
            subscription.created_at,
            subscription.updated_at,
        );
        if subscription.rank != SubscribedFile::UNKNOWN_ROOT_RANK {
            model.rank = Some(i64::from(subscription.rank));
        }
        model.failed_reason = subscription.failed_reason;
        model
    }
}

#[allow(unused_variables)]
#[async_trait]
impl subscriptions_api::Subscriptions for ApiServer {
    async fn create_subscription(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        body: &models::CreateSubscriptionRequest,
    ) -> std::result::Result<subscriptions_api::CreateSubscriptionResponse, ()> {
        let result: std::result::Result<models::Subscription, ApiError> = async {
            let subscription = CreateSubscription::new(&self.state).run(&body.root_hash, &body.file_name).await?;
            Ok(SubscriptionModel::from_engine(subscription))
        }
        .await;
        Ok(match result {
            Ok(subscription) => subscriptions_api::CreateSubscriptionResponse::Status202_TheSubscriptionIsFetching(subscription),
            Err(error) => error.into(),
        })
    }

    async fn list_subscriptions(&self, method: &Method, host: &Host, cookies: &CookieJar) -> std::result::Result<subscriptions_api::ListSubscriptionsResponse, ()> {
        match self.state.service().list_subscriptions().await {
            Ok(subscriptions) => Ok(subscriptions_api::ListSubscriptionsResponse::Status200_KnownSubscriptions(models::SubscriptionList::new(
                subscriptions.into_iter().map(SubscriptionModel::from_engine).collect(),
            ))),
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }

    async fn get_subscription(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::GetSubscriptionPathParams,
    ) -> std::result::Result<subscriptions_api::GetSubscriptionResponse, ()> {
        match self.state.service().find_subscription(&path_params.subscription_id).await {
            Ok(Some(subscription)) => Ok(subscriptions_api::GetSubscriptionResponse::Status200_SubscriptionState(SubscriptionModel::from_engine(
                subscription,
            ))),
            Ok(None) => Ok(ApiError::not_found("no such subscription").into()),
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }

    async fn cancel_subscription(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::CancelSubscriptionPathParams,
    ) -> std::result::Result<subscriptions_api::CancelSubscriptionResponse, ()> {
        let id = &path_params.subscription_id;
        let result = async {
            let Some(current) = self.state.service().find_subscription(id).await? else {
                return Err(ApiError::not_found("no such subscription"));
            };
            if matches!(current.status, SubscribedFileStatus::Finalizing) {
                return Err(ApiError::conflict("the subscription is finalizing"));
            }
            self.state.service().cancel_subscription(id).await?;
            let updated = self.state.service().find_subscription(id).await?.unwrap_or(current);
            Ok(SubscriptionModel::from_engine(updated))
        }
        .await;
        Ok(match result {
            Ok(subscription) => subscriptions_api::CancelSubscriptionResponse::Status200_TheSubscriptionStateAfterTheRequest(subscription),
            Err(error) => error.into(),
        })
    }

    async fn delete_subscription(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::DeleteSubscriptionPathParams,
        query_params: &models::DeleteSubscriptionQueryParams,
    ) -> std::result::Result<subscriptions_api::DeleteSubscriptionResponse, ()> {
        let result = RemoveSubscription::new(&self.state)
            .run(&path_params.subscription_id, query_params.delete_output.unwrap_or(false))
            .await;
        Ok(match result {
            Ok(()) => subscriptions_api::DeleteSubscriptionResponse::Status204_TheSubscriptionIsGone,
            Err(error) => ApiError::from(error).into(),
        })
    }

    async fn get_subscription_content(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        header_params: &models::GetSubscriptionContentHeaderParams,
        path_params: &models::GetSubscriptionContentPathParams,
    ) -> std::result::Result<subscriptions_api::GetSubscriptionContentResponse, ()> {
        Err(())
    }
}

/// The handwritten route that streams a completed output, since the generated router cannot serve ranges.
pub struct SubscriptionContent;

impl SubscriptionContent {
    pub async fn get(State(state): State<Arc<DaemonState>>, Path(id): Path<String>, headers: HeaderMap) -> Response {
        match Self::get_inner(&state, &id, &headers).await {
            Ok(response) => response,
            Err(error) => error.into_response(),
        }
    }

    async fn get_inner(state: &DaemonState, id: &str, headers: &HeaderMap) -> std::result::Result<Response, ApiError> {
        let Some(subscription) = state.service().find_subscription(id).await? else {
            return Err(ApiError::not_found("no such subscription"));
        };
        if subscription.status != SubscribedFileStatus::Completed {
            return Err(ApiError::conflict("the subscription is not completed"));
        }
        let path = subscription.output_path();
        let metadata = tokio::fs::metadata(&path).await?;
        let size = metadata.len();
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let modified = modified.duration_since(SystemTime::UNIX_EPOCH).map(|value| value.as_secs()).unwrap_or(0);
        let etag = format!("\"{size}-{modified}\"");

        let mut builder = Response::builder()
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}\"", subscription.output_name))
            .header("x-content-type-options", "nosniff")
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::ETAG, etag.clone());

        if headers.get(header::IF_NONE_MATCH).and_then(|value| value.to_str().ok()).is_some_and(|value| value == etag) {
            return Ok(builder.status(StatusCode::NOT_MODIFIED).body(Body::empty()).unwrap());
        }

        let mut file = tokio::fs::File::open(&path).await?;
        let (status, start, length) = match headers.get(header::RANGE).and_then(|value| value.to_str().ok()) {
            Some(value) => {
                let (start, end) = Self::parse_range(value, size)?;
                builder = builder.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
                (StatusCode::PARTIAL_CONTENT, start, end - start + 1)
            }
            None => (StatusCode::OK, 0, size),
        };
        builder = builder.header(header::CONTENT_LENGTH, length.to_string());
        if start > 0 {
            file.seek(std::io::SeekFrom::Start(start)).await?;
        }
        let stream = ReaderStream::new(file.take(length));
        Ok(builder.status(status).body(Body::from_stream(stream)).unwrap())
    }

    fn parse_range(value: &str, size: u64) -> std::result::Result<(u64, u64), ApiError> {
        let value = value
            .strip_prefix("bytes=")
            .ok_or_else(|| ApiError::range_not_satisfiable("Range must start with `bytes=`"))?;
        let (start, end) = value.split_once('-').ok_or_else(|| ApiError::range_not_satisfiable("Range must carry a range"))?;
        if start.is_empty() {
            let suffix = end.parse::<u64>().map_err(|_| ApiError::range_not_satisfiable("Range is invalid"))?;
            if suffix == 0 || size == 0 {
                return Err(ApiError::range_not_satisfiable("Range is outside the output"));
            }
            let start = size.saturating_sub(suffix);
            return Ok((start, size - 1));
        }
        let start = start.parse::<u64>().map_err(|_| ApiError::range_not_satisfiable("Range is invalid"))?;
        let end = if end.is_empty() {
            size.saturating_sub(1)
        } else {
            end.parse::<u64>().map_err(|_| ApiError::range_not_satisfiable("Range is invalid"))?
        };
        if start >= size || end < start {
            return Err(ApiError::range_not_satisfiable("Range is outside the output"));
        }
        Ok((start, end.min(size - 1)))
    }
}
