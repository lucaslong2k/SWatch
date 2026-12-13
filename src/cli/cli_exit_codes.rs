use std::fmt;
use std::io::IsTerminal;

pub const EXIT_OK: i32 = 0;
pub const EXIT_GENERAL_ERROR: i32 = 1;
pub const EXIT_USAGE_ERROR: i32 = 2;
pub const EXIT_SERVICE_UNAVAILABLE: i32 = 3;
pub const EXIT_PERMISSION_DENIED: i32 = 4;
pub const EXIT_CANCELLED_OR_NEEDS_CONFIRM: i32 = 5;
pub const EXIT_LOCK_BUSY: i32 = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub code: i32,
    pub message: String,
}

impl CliError {
    fn with_code(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn general(message: impl Into<String>) -> Self {
        Self::with_code(EXIT_GENERAL_ERROR, message)
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::with_code(EXIT_USAGE_ERROR, message)
    }

    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::with_code(EXIT_SERVICE_UNAVAILABLE, message)
    }

    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::with_code(EXIT_PERMISSION_DENIED, message)
    }

    pub fn needs_confirm(message: impl Into<String>) -> Self {
        Self::with_code(EXIT_CANCELLED_OR_NEEDS_CONFIRM, message)
    }

    pub fn lock_busy(message: impl Into<String>) -> Self {
        Self::with_code(EXIT_LOCK_BUSY, message)
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

impl From<crate::utils::api_response::AppError> for CliError {
    fn from(err: crate::utils::api_response::AppError) -> Self {
        use crate::utils::api_response::AppError;
        use http::StatusCode;
        match err {
            AppError::LockBusy(m) => Self::lock_busy(m),
            AppError::ServiceUnavailable(m) => Self::service_unavailable(m),
            AppError::Forbidden(m) => Self::permission_denied(m),
            AppError::StoragePermissionRequired {
                message,
                grant_command,
                ..
            } => Self::permission_denied(format!("{message} Chạy lệnh: {grant_command}")),
            AppError::Coded {
                status, message, ..
            } => match status {
                StatusCode::LOCKED => Self::lock_busy(message),
                StatusCode::SERVICE_UNAVAILABLE => Self::service_unavailable(message),
                StatusCode::FORBIDDEN => Self::permission_denied(message),
                _ => Self::general(message),
            },
            other => Self::general(other.to_string()),
        }
    }
}

pub fn should_colorize_stdout(json_mode: bool) -> bool {
    !json_mode
        && std::io::stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

pub fn paint_status_keyword(word: &str, enabled: bool) -> String {
    if !enabled {
        return word.to_string();
    }
    let code = match word {
        "OK" | "PASS" | "ACTIVE" => "32",
        "WARN" => "33",
        "FAIL" | "ERROR" | "STALLED" => "31",
        _ => return word.to_string(),
    };
    format!("\x1b[{code}m{word}\x1b[0m")
}

impl From<std::io::Error> for CliError {
    fn from(err: std::io::Error) -> Self {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            Self::permission_denied(format!(
                "Thiếu quyền truy cập hệ thống tệp: {err}. Hãy chạy lại với sudo."
            ))
        } else {
            Self::general(format!("Lỗi I/O hệ thống: {err}"))
        }
    }
}
