//! Every refusal the API sends, as RFC 9457 problem details with the codes of Doc 4, 4.7.

use crate::types::{Env, Problem};
use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};

/// Seconds the UI waits before trying again after `DB_UNAVAILABLE`.
pub const DB_RETRY_AFTER_SECS: u64 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// No session, or it ended.
    AuthRequired,
    /// A wrong username or password; never says which.
    LoginFailed,
    PinRequired,
    PinInvalid,
    /// Five wrong PINs in a row: PIN actions wait until this time, by the database's clock.
    PinLocked {
        until: DateTime<Utc>,
    },
    HostRejected,
    /// A WebSocket upgrade from another site's page.
    OriginRejected,
    /// The id exists, but in `owner`, not in the environment of the path (ENV-2).
    EnvMismatch {
        what: &'static str,
        owner: Env,
    },
    /// A bad path or body: 400 for the path and for JSON that isn't JSON, 413 for too large, 415 for not JSON, 422
    /// for JSON with the wrong fields.
    Validation {
        status: StatusCode,
        detail: String,
        /// The body's fields at fault, when the refusal is about some of them.
        fields: Vec<String>,
    },
    NotFound(&'static str),
    RateLimited {
        retry_after_secs: u64,
    },
    DbUnavailable,
    /// Telegram refused or didn't answer: what it said, never with the token (502 `TELEGRAM_FAILED`).
    Telegram(String),
    /// A bug. The id is in the log next to the cause.
    Internal {
        request_id: String,
    },
}

impl ApiError {
    pub fn status(&self) -> StatusCode {
        match self {
            ApiError::AuthRequired | ApiError::LoginFailed => StatusCode::UNAUTHORIZED,
            ApiError::PinRequired | ApiError::PinInvalid | ApiError::OriginRejected => {
                StatusCode::FORBIDDEN
            }
            ApiError::PinLocked { .. } => StatusCode::LOCKED,
            ApiError::HostRejected => StatusCode::MISDIRECTED_REQUEST,
            ApiError::EnvMismatch { .. } => StatusCode::CONFLICT,
            ApiError::Validation { status, .. } => *status,
            ApiError::NotFound(_) => StatusCode::NOT_FOUND,
            ApiError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            ApiError::DbUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            ApiError::Telegram(_) => StatusCode::BAD_GATEWAY,
            ApiError::Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            ApiError::AuthRequired => "AUTH_REQUIRED",
            ApiError::LoginFailed => "LOGIN_FAILED",
            ApiError::PinRequired => "PIN_REQUIRED",
            ApiError::PinInvalid => "PIN_INVALID",
            ApiError::PinLocked { .. } => "PIN_LOCKED",
            ApiError::HostRejected => "HOST_REJECTED",
            ApiError::OriginRejected => "ORIGIN_REJECTED",
            ApiError::EnvMismatch { .. } => "ENV_MISMATCH",
            ApiError::Validation { .. } => "VALIDATION",
            ApiError::NotFound(_) => "NOT_FOUND",
            ApiError::RateLimited { .. } => "RATE_LIMITED",
            ApiError::DbUnavailable => "DB_UNAVAILABLE",
            ApiError::Telegram(_) => "TELEGRAM_FAILED",
            ApiError::Internal { .. } => "INTERNAL",
        }
    }

    fn title_and_detail(&self) -> (String, Option<String>) {
        match self {
            ApiError::AuthRequired => ("Sign in first".into(), None),
            ApiError::LoginFailed => ("Wrong username or password".into(), None),
            ApiError::PinRequired => ("This action needs your PIN".into(), None),
            ApiError::PinInvalid => ("Wrong PIN".into(), None),
            ApiError::PinLocked { until } => (
                "PIN actions are locked after 5 wrong PINs".into(),
                Some(format!(
                    "Locked until {}",
                    until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                )),
            ),
            ApiError::HostRejected => ("Unknown Host header".into(), None),
            ApiError::OriginRejected => ("WebSocket from another site".into(), None),
            ApiError::EnvMismatch { what, owner } => (
                format!("This {what} belongs to another environment"),
                Some(format!("It belongs to {}", owner.as_path())),
            ),
            ApiError::Validation { detail, .. } => ("Bad request".into(), Some(detail.clone())),
            ApiError::NotFound(what) => (format!("No such {what}"), None),
            ApiError::RateLimited { .. } => ("Too many requests".into(), None),
            ApiError::DbUnavailable => ("The database isn't answering".into(), None),
            ApiError::Telegram(what) => ("Telegram didn't take it".into(), Some(what.clone())),
            ApiError::Internal { request_id } => (
                "Something went wrong in the service".into(),
                Some(format!("Request id {request_id}")),
            ),
        }
    }

    pub fn problem(&self) -> Problem {
        let (title, detail) = self.title_and_detail();
        Problem {
            kind: "about:blank".into(),
            title,
            status: self.status().as_u16(),
            code: self.code().into(),
            detail,
            fields: match self {
                ApiError::Validation { fields, .. } if !fields.is_empty() => Some(fields.clone()),
                _ => None,
            },
        }
    }

    /// A bug: logs `cause` with a fresh request id and answers with the id only.
    pub fn internal(cause: impl std::fmt::Display) -> ApiError {
        let request_id = uuid::Uuid::new_v4().to_string();
        tracing::error!(event = "API_INTERNAL", request_id = %request_id, cause = %cause, "API request failed");
        ApiError::Internal { request_id }
    }

    pub fn validation(status: StatusCode, detail: impl Into<String>) -> ApiError {
        ApiError::Validation {
            status,
            detail: detail.into(),
            fields: Vec::new(),
        }
    }

    /// A body whose `fields` were refused (422), with what is wrong with each in `detail`.
    pub fn fields(detail: impl Into<String>, fields: Vec<String>) -> ApiError {
        ApiError::Validation {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            detail: detail.into(),
            fields,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut r = (self.status(), Json(self.problem())).into_response();
        let h = r.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        let retry = match &self {
            ApiError::RateLimited { retry_after_secs } => Some(*retry_after_secs),
            ApiError::DbUnavailable => Some(DB_RETRY_AFTER_SECS),
            ApiError::PinLocked { until } => {
                let left = (*until - Utc::now()).num_seconds();
                Some(u64::try_from(left).unwrap_or(0).max(1))
            }
            _ => None,
        };
        if let Some(s) = retry {
            h.insert(header::RETRY_AFTER, HeaderValue::from(s));
        }
        r
    }
}
