use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use axum_extra::extract::CookieJar;
use headers::Host;

use omnius_axus_engine::model::LibraryEntryKind;
use omnius_axus_interface::{apis::library as library_api, models};

use crate::interface::{
    error::{ApiError, impl_from_api_error},
    server::ApiServer,
};

impl_from_api_error!(library_api::ListLibraryRootsResponse {});
impl_from_api_error!(library_api::ListLibraryEntriesResponse {
    StatusCode::BAD_REQUEST => Status400_TheRequestIsMalformed,
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
});

#[allow(unused_variables)]
#[async_trait]
impl library_api::Library for ApiServer {
    async fn list_library_roots(&self, method: &Method, host: &Host, cookies: &CookieJar) -> std::result::Result<library_api::ListLibraryRootsResponse, ()> {
        let roots = self
            .state
            .engine
            .library
            .roots()
            .map(|root| models::LibraryRoot::new(root.id.clone(), root.name.clone()))
            .collect();
        Ok(library_api::ListLibraryRootsResponse::Status200_LibraryRoots(models::LibraryRootList::new(roots)))
    }

    async fn list_library_entries(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::ListLibraryEntriesPathParams,
        query_params: &models::ListLibraryEntriesQueryParams,
    ) -> std::result::Result<library_api::ListLibraryEntriesResponse, ()> {
        match self
            .state
            .engine
            .library
            .entries(&path_params.root_id, query_params.path.as_deref().unwrap_or_default())
            .await
        {
            Ok(entries) => {
                let entries = entries
                    .into_iter()
                    .map(|entry| {
                        let kind = match entry.kind {
                            LibraryEntryKind::File => "file",
                            LibraryEntryKind::Directory => "directory",
                        };
                        let mut model = models::LibraryEntry::new(entry.name, kind.to_string());
                        model.size = Some(entry.size);
                        model
                    })
                    .collect();
                Ok(library_api::ListLibraryEntriesResponse::Status200_EntriesOfTheDirectory(models::LibraryEntryList::new(
                    entries,
                )))
            }
            Err(error) => Ok(ApiError::from(error).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use http::StatusCode;
    use serde_json::json;
    use testresult::TestResult;

    use crate::interface::test_support::TestDaemon;

    #[tokio::test]
    async fn a_library_file_publishes_without_an_upload() -> TestResult {
        let library = tempfile::tempdir()?;
        std::fs::write(library.path().join("movie.bin"), b"a library file")?;
        let daemon = TestDaemon::start_with(vec![], None, vec![library.path().to_path_buf()]).await?;

        let (status, roots) = daemon.get_json("/api/v1/library/roots").await?;
        assert_eq!(status, StatusCode::OK);
        let root_id = roots["roots"][0]["id"].as_str().unwrap();
        let (status, entries) = daemon.get_json(&format!("/api/v1/library/roots/{root_id}/entries")).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(entries["entries"][0]["name"], "movie.bin");
        assert_eq!(entries["entries"][0]["kind"], "file");

        let (status, _) = daemon
            .request_json(
                "POST",
                "/api/v1/published-files",
                &json!({"source": {"kind": "library", "rootId": root_id, "path": "movie.bin"}}),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        let (status, _) = daemon
            .request_json(
                "POST",
                "/api/v1/published-files",
                &json!({"source": {"kind": "library", "rootId": root_id, "path": "../movie.bin"}}),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (_, list) = daemon.get_json("/api/v1/published-files").await?;
        let id = list["publishedFiles"][0]["id"].as_str().unwrap();
        let committed = daemon.wait_status(&format!("/api/v1/published-files/{id}"), "Committed").await?;
        assert!(committed["rootHash"].is_string());
        daemon.stop().await;
        Ok(())
    }
}
