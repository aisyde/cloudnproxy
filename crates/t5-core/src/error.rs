//! 核心业务错误类型：与 HTTP / UI 无关，由 API 层映射为 Problem Details。

use serde::Serialize;
use std::fmt;

/// 稳定的错误大类，供 API 层映射 HTTP 状态码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreErrorKind {
    Validation,
    ConfigConflict,
    BenchmarkRunning,
    NotFound,
    SaveFailed,
    ApplyFailed,
    RollbackFailed,
    Upstream,
    Timeout,
    Internal,
}

/// 核心层公开结构化错误。`code()` 与契约中的机器可读错误码对齐。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    Validation(String),
    InvalidConfig(String),
    InvalidSpeedUrl(String),
    ConfigConflict(String),
    BenchmarkRunning(String),
    NotFound(String),
    SaveFailed(String),
    ApplyFailed(String),
    RollbackFailed(String),
    Upstream(String),
    Timeout(String),
    Internal(String),
    NoNodesToBenchmark(String),
}

impl CoreError {
    pub fn validation(msg: impl Into<String>) -> Self {
        Self::Validation(msg.into())
    }

    pub fn invalid_config(msg: impl Into<String>) -> Self {
        Self::InvalidConfig(msg.into())
    }

    pub fn invalid_speed_url(msg: impl Into<String>) -> Self {
        Self::InvalidSpeedUrl(msg.into())
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::ConfigConflict(msg.into())
    }

    pub fn benchmark_running(msg: impl Into<String>) -> Self {
        Self::BenchmarkRunning(msg.into())
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::NotFound(msg.into())
    }

    pub fn save_failed(msg: impl Into<String>) -> Self {
        Self::SaveFailed(msg.into())
    }

    pub fn apply_failed(msg: impl Into<String>) -> Self {
        Self::ApplyFailed(msg.into())
    }

    pub fn rollback_failed(msg: impl Into<String>) -> Self {
        Self::RollbackFailed(msg.into())
    }

    pub fn upstream(msg: impl Into<String>) -> Self {
        Self::Upstream(msg.into())
    }

    pub fn timeout(msg: impl Into<String>) -> Self {
        Self::Timeout(msg.into())
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(msg.into())
    }

    pub fn kind(&self) -> CoreErrorKind {
        match self {
            Self::Validation(_) | Self::InvalidConfig(_) | Self::InvalidSpeedUrl(_) | Self::NoNodesToBenchmark(_) => {
                CoreErrorKind::Validation
            }
            Self::ConfigConflict(_) => CoreErrorKind::ConfigConflict,
            Self::BenchmarkRunning(_) => CoreErrorKind::BenchmarkRunning,
            Self::NotFound(_) => CoreErrorKind::NotFound,
            Self::SaveFailed(_) => CoreErrorKind::SaveFailed,
            Self::ApplyFailed(_) => CoreErrorKind::ApplyFailed,
            Self::RollbackFailed(_) => CoreErrorKind::RollbackFailed,
            Self::Upstream(_) => CoreErrorKind::Upstream,
            Self::Timeout(_) => CoreErrorKind::Timeout,
            Self::Internal(_) => CoreErrorKind::Internal,
        }
    }

    /// 契约中的稳定 `code`。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Validation(_) => "validation_failed",
            Self::InvalidConfig(_) => "invalid_config",
            Self::InvalidSpeedUrl(_) => "invalid_speed_url",
            Self::NoNodesToBenchmark(_) => "no_nodes_to_benchmark",
            Self::ConfigConflict(_) => "config_conflict",
            Self::BenchmarkRunning(_) => "benchmark_running",
            Self::NotFound(_) => "not_found",
            Self::SaveFailed(_) => "config_save_failed",
            Self::ApplyFailed(_) => "apply_config_failed",
            Self::RollbackFailed(_) => "rollback_failed",
            Self::Upstream(_) => "upstream_failed",
            Self::Timeout(_) => "upstream_timeout",
            Self::Internal(_) => "internal_error",
        }
    }

    /// 对应的 HTTP 状态码建议（API 层可直接使用或覆盖）。
    pub fn status_u16(&self) -> u16 {
        match self {
            Self::Validation(_) | Self::InvalidConfig(_) | Self::InvalidSpeedUrl(_) | Self::NoNodesToBenchmark(_) => 400,
            Self::NotFound(_) => 404,
            Self::ConfigConflict(_) | Self::BenchmarkRunning(_) => 409,
            Self::Upstream(_) => 502,
            Self::Timeout(_) => 504,
            Self::SaveFailed(_) | Self::ApplyFailed(_) | Self::RollbackFailed(_) | Self::Internal(_) => 500,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Validation(s)
            | Self::InvalidConfig(s)
            | Self::InvalidSpeedUrl(s)
            | Self::ConfigConflict(s)
            | Self::BenchmarkRunning(s)
            | Self::NotFound(s)
            | Self::SaveFailed(s)
            | Self::ApplyFailed(s)
            | Self::RollbackFailed(s)
            | Self::Upstream(s)
            | Self::Timeout(s)
            | Self::Internal(s)
            | Self::NoNodesToBenchmark(s) => s.as_str(),
        }
    }

    /// 把错误消息中的已知敏感字符串替换为 `***`。
    pub fn redacted(self, secrets: &[&str]) -> Self {
        let mut msg = self.message().to_string();
        for secret in secrets {
            if !secret.is_empty() {
                msg = msg.replace(secret, "***");
            }
        }
        match self {
            Self::Validation(_) => Self::Validation(msg),
            Self::InvalidConfig(_) => Self::InvalidConfig(msg),
            Self::InvalidSpeedUrl(_) => Self::InvalidSpeedUrl(msg),
            Self::ConfigConflict(_) => Self::ConfigConflict(msg),
            Self::BenchmarkRunning(_) => Self::BenchmarkRunning(msg),
            Self::NotFound(_) => Self::NotFound(msg),
            Self::SaveFailed(_) => Self::SaveFailed(msg),
            Self::ApplyFailed(_) => Self::ApplyFailed(msg),
            Self::RollbackFailed(_) => Self::RollbackFailed(msg),
            Self::Upstream(_) => Self::Upstream(msg),
            Self::Timeout(_) => Self::Timeout(msg),
            Self::Internal(_) => Self::Internal(msg),
            Self::NoNodesToBenchmark(_) => Self::NoNodesToBenchmark(msg),
        }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CoreError {}

impl From<CoreError> for String {
    fn from(e: CoreError) -> Self {
        e.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_codes_and_display() {
        let e = CoreError::BenchmarkRunning("busy".into());
        assert_eq!(e.kind(), CoreErrorKind::BenchmarkRunning);
        assert_eq!(e.code(), "benchmark_running");
        assert_eq!(e.status_u16(), 409);
        assert_eq!(e.to_string(), "busy");

        let nf = CoreError::not_found("missing");
        assert_eq!(nf.kind(), CoreErrorKind::NotFound);
        assert_eq!(nf.status_u16(), 404);

        let s: String = CoreError::SaveFailed("disk full".into()).into();
        assert_eq!(s, "disk full");
    }
}
