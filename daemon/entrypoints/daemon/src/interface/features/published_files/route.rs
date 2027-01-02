use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse as _, Response},
};
use futures_util::StreamExt as _;

use omnius_axus_engine::model::{AppendContentResult, PublishedFile, PublishedFileStatus};

use crate::{interface::error::ApiError, state::DaemonState};

use super::PublishedFileModel;

/// Receives upload bytes as a stream, in front of the generated route that would buffer the body.
pub struct UploadContentRoute;

impl UploadContentRoute {
    pub const PATH: &str = "/api/v1/published-files/{publishedFileId}/content";

    const MAX_CHUNK_BYTES: usize = 64 * 1024 * 1024;

    pub async fn put(State(state): State<Arc<DaemonState>>, Path(id): Path<String>, headers: HeaderMap, request: Request) -> Response {
        match Self::receive(&state, &id, &headers, request).await {
            Ok(published_file) => (StatusCode::OK, Json(PublishedFileModel::from_engine(published_file))).into_response(),
            Err(error) => error.into_response(),
        }
    }

    async fn receive(state: &DaemonState, id: &str, headers: &HeaderMap, request: Request) -> std::result::Result<PublishedFile, ApiError> {
        let range = headers
            .get("content-range")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| ApiError::invalid_request("Content-Range is required"))?;
        let range = ContentRange::parse(range)?;
        let Some(current) = state.engine.file.get_published_file(id).await? else {
            return Err(ApiError::not_found("no such published file"));
        };
        if current.status != PublishedFileStatus::Receiving {
            return Err(ApiError::conflict("the published file is not receiving content"));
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
            let result = state.engine.file.append_published_file_content(id, offset, chunk).await?;
            match result {
                AppendContentResult::Accepted { received_bytes } => offset = received_bytes,
                AppendContentResult::OffsetMismatch { received_bytes } => {
                    return Err(ApiError::conflict("the offset does not match the received offset").with_received_bytes(received_bytes));
                }
                AppendContentResult::TooLarge { size } => {
                    return Err(ApiError::payload_too_large(format!("the content is over the declared size {size}")));
                }
                AppendContentResult::NotReceiving => {
                    return Err(ApiError::conflict("the published file is not receiving content"));
                }
            }
        }
        if total != range.end - range.start + 1 {
            return Err(ApiError::invalid_request("the body is shorter than Content-Range"));
        }
        let Some(published_file) = state.engine.file.get_published_file(id).await? else {
            return Err(ApiError::not_found("no such published file"));
        };
        Ok(published_file)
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

#[cfg(test)]
mod tests {
    use axum::body::to_bytes;
    use http::StatusCode;
    use serde_json::Value;
    use testresult::TestResult;

    use crate::interface::test_support::TestDaemon;

    #[tokio::test]
    async fn an_offset_mismatch_reports_the_received_bytes() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let published_file = daemon.create_published_file("a.bin", 4).await?;
        let id = published_file["id"].as_str().unwrap();
        assert_eq!(published_file["status"], "Receiving");
        assert_eq!(published_file["receivedBytes"], 0);

        let accepted = daemon.put_chunk(id, 0, b"ab", 4).await?;
        assert_eq!(accepted.status(), StatusCode::OK);
        let value: Value = serde_json::from_slice(&to_bytes(accepted.into_body(), usize::MAX).await?)?;
        assert_eq!(value["receivedBytes"], 2);
        assert_eq!(value["status"], "Receiving");

        let rejected = daemon.put_chunk(id, 3, b"d", 4).await?;
        assert_eq!(rejected.status(), StatusCode::CONFLICT);
        let value: Value = serde_json::from_slice(&to_bytes(rejected.into_body(), usize::MAX).await?)?;
        assert_eq!(value["receivedBytes"], 2);

        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn an_upload_and_the_session_resume_after_a_restart() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let content: Vec<u8> = (0..2 * 1024 * 1024 + 3).map(|i: u32| (i % 251) as u8).collect();
        let published_file = daemon.create_published_file("resume.bin", content.len()).await?;
        let id = published_file["id"].as_str().unwrap().to_string();
        let split = content.len() / 2;
        assert_eq!(daemon.put_chunk(&id, 0, &content[..split], content.len()).await?.status(), StatusCode::OK);

        let (dir, conf, cookie) = daemon.stop_for_restart().await;
        let daemon = TestDaemon::restart(dir, conf, cookie).await?;

        let (status, value) = daemon.get_json(&format!("/api/v1/published-files/{id}")).await?;
        assert_eq!(status, StatusCode::OK, "the session must survive the restart: {value}");
        assert_eq!(value["receivedBytes"], split);
        assert_eq!(value["status"], "Receiving");

        assert_eq!(daemon.put_chunk(&id, split, &content[split..], content.len()).await?.status(), StatusCode::OK);
        let committed = daemon.wait_status(&format!("/api/v1/published-files/{id}"), "Committed").await?;
        assert!(committed["rootHash"].is_string());

        daemon.stop().await;
        Ok(())
    }
}
