use std::{sync::Arc, time::SystemTime};

use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse as _, Response},
};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use tokio_util::io::ReaderStream;

use omnius_axus_engine::model::SubscribedFileStatus;

use crate::{interface::error::ApiError, state::DaemonState};

/// Sends an output as a stream, in front of the generated route that would build the body in memory.
pub struct DownloadContentRoute;

impl DownloadContentRoute {
    pub const PATH: &str = "/api/v1/subscribed-files/{subscribedFileId}/content";

    pub async fn get(State(state): State<Arc<DaemonState>>, Path(id): Path<String>, headers: HeaderMap) -> Response {
        match Self::send(&state, &id, &headers).await {
            Ok(response) => response,
            Err(error) => error.into_response(),
        }
    }

    async fn send(state: &DaemonState, id: &str, headers: &HeaderMap) -> std::result::Result<Response, ApiError> {
        let Some(subscribed_file) = state.service().get_subscribed_file(id).await? else {
            return Err(ApiError::not_found("no such subscribed file"));
        };
        if subscribed_file.status != SubscribedFileStatus::Completed {
            return Err(ApiError::conflict("the subscribed file is not completed"));
        }
        let path = subscribed_file.output_path;
        let metadata = tokio::fs::metadata(&path).await?;
        let size = metadata.len();
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let modified = modified.duration_since(SystemTime::UNIX_EPOCH).map(|value| value.as_secs()).unwrap_or(0);
        let etag = format!("\"{size}-{modified}\"");

        let mut builder = Response::builder()
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}\"", subscribed_file.output_name))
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

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use http::{Request, StatusCode};
    use serde_json::json;
    use testresult::TestResult;

    use crate::interface::test_support::TestDaemon;

    #[tokio::test]
    async fn two_daemons_transfer_a_file_through_the_api() -> TestResult {
        let publisher = TestDaemon::start().await?;
        let subscriber = TestDaemon::start_with(vec![publisher.state.service().my_node_profile().clone()], None, vec![]).await?;
        let content: Vec<u8> = (0..3 * 1024 * 1024 + 17).map(|i: u32| (i % 251) as u8).collect();

        let published_file = publisher.create_published_file("movie.bin", content.len()).await?;
        let id = published_file["id"].as_str().unwrap();
        let chunk = 1024 * 1024;
        for offset in (0..content.len()).step_by(chunk) {
            let end = (offset + chunk).min(content.len());
            let response = publisher.put_chunk(id, offset, &content[offset..end], content.len()).await?;
            assert_eq!(response.status(), StatusCode::OK);
        }
        let uri = format!("/api/v1/published-files/{id}");
        let committed = publisher.wait_status(&uri, "Committed").await?;
        let root_hash = committed["rootHash"].as_str().unwrap();

        let (status, subscribed_file) = subscriber
            .request_json("POST", "/api/v1/subscribed-files", &json!({"rootHash": root_hash, "fileName": "movie.bin"}))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{subscribed_file}");
        let id = subscribed_file["id"].as_str().unwrap();
        let uri = format!("/api/v1/subscribed-files/{id}");
        subscriber.wait_status(&uri, "Completed").await?;

        let (status, downloaded) = subscriber.request("GET", &format!("{uri}/content"), Body::empty()).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(downloaded.as_ref(), content.as_slice());

        let request = Request::builder()
            .uri(format!("{uri}/content"))
            .header("host", "localhost")
            .header("range", "bytes=10-19")
            .body(Body::empty())?;
        let response = subscriber.send(request).await?;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()["content-type"], "application/octet-stream");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert!(response.headers()["content-disposition"].to_str()?.starts_with("attachment"));
        let range = to_bytes(response.into_body(), usize::MAX).await?;
        assert_eq!(range.as_ref(), &content[10..20]);

        let (status, _) = subscriber.request("DELETE", &uri, Body::empty()).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = subscriber.get_json(&uri).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let output = subscriber.state.conf.storage.download_dir.join("movie.bin");
        assert_eq!(tokio::fs::read(output).await?, content, "the output outlives its subscribed file");

        subscriber.stop().await;
        publisher.stop().await;
        Ok(())
    }
}
