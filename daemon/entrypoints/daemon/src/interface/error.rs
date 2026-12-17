use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

use omnius_axus_engine::ErrorKind as EngineErrorKind;
use omnius_axus_interface::models;

use crate::{prelude::*, usecase::error::UsecaseError};

/// What a request failed with, in the terms of the REST contract.
pub struct ApiError {
    status: StatusCode,
    body: models::ErrorResponse,
}

impl ApiError {
    pub fn new(status: StatusCode, kind: models::ErrorKind, message: impl Into<String>) -> Self {
        let mut body = models::ErrorResponse::new(kind);
        body.message = Some(message.into());
        Self { status, body }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, models::ErrorKind::InvalidRequest, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, models::ErrorKind::Unauthorized, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, models::ErrorKind::Forbidden, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, models::ErrorKind::NotFound, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, models::ErrorKind::Conflict, message)
    }

    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, models::ErrorKind::PayloadTooLarge, message)
    }

    pub fn range_not_satisfiable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::RANGE_NOT_SATISFIABLE, models::ErrorKind::InvalidRequest, message)
    }

    pub fn internal(error: &dyn std::fmt::Debug) -> Self {
        error!(?error, "request failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, models::ErrorKind::InternalServerError, "unexpected server error")
    }

    pub fn with_received_bytes(mut self, received: i64) -> Self {
        self.body.received_bytes = Some(received);
        self
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn into_body(self) -> models::ErrorResponse {
        self.body
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body)).into_response()
    }
}

impl From<std::io::Error> for ApiError {
    fn from(error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::StorageFull {
            return Self::new(StatusCode::INSUFFICIENT_STORAGE, models::ErrorKind::InsufficientStorage, "no space left on the volume");
        }
        Self::internal(&error)
    }
}

impl From<crate::error::Error> for ApiError {
    fn from(error: crate::error::Error) -> Self {
        let message = omnius_core_base::error::OmniError::message(&error).unwrap_or("rejected").to_string();
        match omnius_core_base::error::OmniError::kind(&error) {
            crate::error::ErrorKind::NotFound => Self::not_found(message),
            _ => Self::invalid_request(message),
        }
    }
}

impl From<omnius_axus_engine::Error> for ApiError {
    fn from(error: omnius_axus_engine::Error) -> Self {
        let message = error.message().unwrap_or("rejected").to_string();
        match error.kind() {
            EngineErrorKind::NotFound => Self::not_found(message),
            EngineErrorKind::AlreadyExists | EngineErrorKind::Reject => Self::conflict(message),
            EngineErrorKind::InvalidFormat => Self::invalid_request(message),
            _ => Self::internal(&error),
        }
    }
}

impl From<UsecaseError> for ApiError {
    fn from(error: UsecaseError) -> Self {
        match error {
            UsecaseError::Invalid(message) => Self::invalid_request(message),
            UsecaseError::NotFound(message) => Self::not_found(message),
            UsecaseError::Conflict(message) => Self::conflict(message),
            UsecaseError::TooLarge(message) => Self::payload_too_large(message),
            UsecaseError::Internal(message) => Self::internal(&message),
            UsecaseError::Daemon(error) => error.into(),
            UsecaseError::Engine(error) => error.into(),
            UsecaseError::Io(error) => error.into(),
        }
    }
}

/// Maps an [`ApiError`] onto the generated response enum of one operation.
macro_rules! impl_from_api_error {
    ($response:ty { $($status:path => $variant:ident),* $(,)? }) => {
        impl From<$crate::interface::error::ApiError> for $response {
            fn from(error: $crate::interface::error::ApiError) -> Self {
                match error.status() {
                    $($status => Self::$variant(error.into_body()),)*
                    _ => Self::Status500_InternalServerError(error.into_body()),
                }
            }
        }
    };
}

pub(crate) use impl_from_api_error;
