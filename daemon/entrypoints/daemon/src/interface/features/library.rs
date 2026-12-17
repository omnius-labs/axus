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
            .engine()
            .library()
            .roots()
            .into_iter()
            .map(|root| models::LibraryRoot::new(root.id, root.name))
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
            .engine()
            .library()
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
