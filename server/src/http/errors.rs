//! Structured JSON HTTP error responses matching Go `api.fail`.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::auth::AuthError;
use crate::db::DbError;

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    pub retry_after: Option<u64>,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after: None,
        }
    }

    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, msg)
    }

    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, msg)
    }

    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, msg)
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, msg)
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, msg)
    }

    pub fn unprocessable(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, msg)
    }

    pub fn gone(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::GONE, msg)
    }

    /// 构造带 60 秒重试提示的 429 限流错误响应。
    pub fn too_many_requests(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: msg.into(),
            retry_after: Some(60),
        }
    }

    pub fn service_unavailable(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, msg)
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, msg)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut resp = (self.status, Json(json!({ "error": self.message }))).into_response();
        if let Some(secs) = self.retry_after {
            if let Ok(val) = secs.to_string().parse() {
                resp.headers_mut().insert(axum::http::header::RETRY_AFTER, val);
            }
        }
        resp
    }
}

impl From<AuthError> for ApiError {
    fn from(err: AuthError) -> Self {
        match err {
            AuthError::Credentials => Self::unauthorized("密码错误。"),
            AuthError::Session => Self::unauthorized("登录会话已过期。"),
            AuthError::CurrentPassword => Self::forbidden(err.to_string()),
            AuthError::UpgradeRequired => Self::conflict(err.to_string()),
            AuthError::RateLimit(seconds) => Self {
                status: StatusCode::TOO_MANY_REQUESTS,
                message: err.to_string(),
                retry_after: Some(seconds),
            },
            AuthError::PasswordPolicy | AuthError::SamePassword => Self::bad_request(err.to_string()),
            AuthError::Bootstrap(m) => Self::internal(m),
            AuthError::Db(e) => {
                tracing::error!(error = %e, "auth database failure");
                Self::internal("服务暂时无法处理此请求。")
            }
        }
    }
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::Sqlite(rusqlite::Error::InvalidParameterName(ref key)) if key == "E_BUSY:outbox" => {
                let mut response = Self::service_unavailable("E_BUSY 设备待确认消息已达上限，请稍后重试。");
                response.retry_after = Some(5);
                response
            }
            DbError::MetricsUnavailable => {
                Self::service_unavailable("指标存储处于维护或降级状态，请稍后重试。")
            }
            other => {
                tracing::error!(error = %other, "database error");
                Self::internal("服务暂时无法处理此请求。")
            }
        }
    }
}
