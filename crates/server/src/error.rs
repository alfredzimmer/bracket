use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// An error with a message meant for the user, or an internal failure (logged, shown generically).
#[derive(Debug)]
pub enum ApiError {
    Http(StatusCode, String),
    Internal(String),
}

pub type ApiResult<T> = Result<T, ApiError>;

pub fn http(status: u16, msg: impl Into<String>) -> ApiError {
    ApiError::Http(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST), msg.into())
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        ApiError::Internal(format!("sqlite: {e}"))
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Http(s, m) => write!(f, "{} {m}", s.as_u16()),
            ApiError::Internal(m) => write!(f, "internal: {m}"),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            ApiError::Http(s, m) => (s, m),
            ApiError::Internal(m) => {
                eprintln!("[api] {m}");
                (StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong on the server.".to_string())
            }
        };
        (status, [("cache-control", "no-store")], Json(json!({ "error": msg }))).into_response()
    }
}
