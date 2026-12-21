//! Mapping of use case errors to HTTP responses.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use tracing::{error, warn};

use crate::app::AppError;

/// A JSON error response: `{"error": "<message>"}`.
#[derive(Debug)]
pub struct ApiError(pub AppError);

impl From<AppError> for ApiError {
    fn from(err: AppError) -> Self {
        Self(err)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match &self.0 {
            AppError::Invalid(err) => (StatusCode::BAD_REQUEST, err.to_string()),
            AppError::Unauthorized(reason) => {
                warn!(reason = %reason, "unauthorized request");
                (StatusCode::UNAUTHORIZED, "unauthorized".to_owned())
            }
            AppError::Forbidden(message) => (StatusCode::FORBIDDEN, message.clone()),
            AppError::NotFound(what) => (StatusCode::NOT_FOUND, format!("{what} not found")),
            AppError::Conflict(message) => (StatusCode::CONFLICT, message.clone()),
            AppError::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message.clone()),
            AppError::Upstream(message) => {
                warn!(error = %message, "upstream failure");
                (StatusCode::BAD_GATEWAY, message.clone())
            }
            AppError::Internal(details) => {
                error!(error = %details, "internal error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal error".to_owned(),
                )
            }
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}
