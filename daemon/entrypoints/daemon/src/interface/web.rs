use std::{path::PathBuf, sync::Arc};

use axum::{
    extract::Request,
    http::{StatusCode, header},
    response::IntoResponse as _,
};
use tower::ServiceExt as _;

/// The static files of the browser client.
pub struct WebAssets {
    dir: PathBuf,
}

impl WebAssets {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Serves the files of the directory outside `/api`, and `index.html` for a path without a file.
    pub fn router(self, api: axum::Router) -> axum::Router {
        let api = Arc::new(api);
        let files = Arc::new(self.dir);
        axum::Router::new().fallback(move |request: Request| {
            let api = api.clone();
            let files = files.clone();
            async move {
                if request.uri().path().starts_with("/api") {
                    return api
                        .as_ref()
                        .clone()
                        .oneshot(request)
                        .await
                        .unwrap_or_else(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response());
                }
                let relative = request.uri().path().trim_start_matches('/');
                let mut resolved = files.as_ref().clone();
                for component in std::path::Path::new(relative).components() {
                    if let std::path::Component::Normal(part) = component {
                        resolved.push(part);
                    }
                }
                let target = if resolved.is_file() { resolved } else { files.join("index.html") };
                match tokio::fs::read(&target).await {
                    Ok(bytes) => ([(header::CONTENT_TYPE, Self::content_type(&target))], bytes).into_response(),
                    Err(error) => (StatusCode::NOT_FOUND, error.to_string()).into_response(),
                }
            }
        })
    }

    fn content_type(path: &std::path::Path) -> &'static str {
        match path.extension().and_then(|extension| extension.to_str()).unwrap_or_default() {
            "html" => "text/html; charset=utf-8",
            "js" => "text/javascript; charset=utf-8",
            "mjs" => "text/javascript; charset=utf-8",
            "css" => "text/css; charset=utf-8",
            "json" => "application/json",
            "svg" => "image/svg+xml",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "ico" => "image/x-icon",
            "woff" => "font/woff",
            "woff2" => "font/woff2",
            "map" => "application/json",
            _ => "application/octet-stream",
        }
    }
}
