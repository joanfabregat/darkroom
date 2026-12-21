//! Stable error codes and the job error type (contract v1, "Errors").

use serde::Serialize;

/// A stable error code. Each maps to one HTTP status and one `retryable` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    Unauthorized,
    SourceNotFound,
    TooLarge,
    UnsupportedFormat,
    DecodeFailed,
    StorageError,
    Busy,
    Timeout,
    Internal,
}

impl ErrorCode {
    pub fn http_status(self) -> u16 {
        match self {
            ErrorCode::InvalidRequest => 400,
            ErrorCode::Unauthorized => 401,
            ErrorCode::SourceNotFound => 404,
            ErrorCode::TooLarge => 413,
            ErrorCode::UnsupportedFormat => 415,
            ErrorCode::DecodeFailed => 422,
            ErrorCode::StorageError => 502,
            ErrorCode::Busy => 503,
            ErrorCode::Timeout => 504,
            ErrorCode::Internal => 500,
        }
    }

    pub fn retryable(self) -> bool {
        matches!(
            self,
            ErrorCode::StorageError | ErrorCode::Busy | ErrorCode::Timeout | ErrorCode::Internal
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidRequest => "invalid_request",
            ErrorCode::Unauthorized => "unauthorized",
            ErrorCode::SourceNotFound => "source_not_found",
            ErrorCode::TooLarge => "too_large",
            ErrorCode::UnsupportedFormat => "unsupported_format",
            ErrorCode::DecodeFailed => "decode_failed",
            ErrorCode::StorageError => "storage_error",
            ErrorCode::Busy => "busy",
            ErrorCode::Timeout => "timeout",
            ErrorCode::Internal => "internal",
        }
    }
}

/// An error that ends a job. `message` is returned to the caller, so it must not
/// contain secrets, credentials or host paths outside the scratch directory.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{}: {message}", code.as_str())]
pub struct JobError {
    pub code: ErrorCode,
    pub message: String,
}

impl JobError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidRequest, message)
    }
    pub fn source_not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::SourceNotFound, message)
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::UnsupportedFormat, message)
    }
    pub fn decode(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::DecodeFailed, message)
    }
    pub fn too_large(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::TooLarge, message)
    }
    pub fn storage(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::StorageError, message)
    }
    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Timeout, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_and_retryable_match_contract() {
        let table = [
            (ErrorCode::InvalidRequest, 400, false),
            (ErrorCode::Unauthorized, 401, false),
            (ErrorCode::SourceNotFound, 404, false),
            (ErrorCode::TooLarge, 413, false),
            (ErrorCode::UnsupportedFormat, 415, false),
            (ErrorCode::DecodeFailed, 422, false),
            (ErrorCode::StorageError, 502, true),
            (ErrorCode::Busy, 503, true),
            (ErrorCode::Timeout, 504, true),
            (ErrorCode::Internal, 500, true),
        ];
        for (code, status, retry) in table {
            assert_eq!(code.http_status(), status, "{code:?}");
            assert_eq!(code.retryable(), retry, "{code:?}");
            assert_eq!(
                serde_json::to_value(code).unwrap(),
                serde_json::Value::String(code.as_str().into())
            );
        }
    }
}
