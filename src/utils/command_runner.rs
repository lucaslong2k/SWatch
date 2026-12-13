use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::process::Command;

use crate::utils::api_response::AppError;
pub use crate::utils::command_result::CommandResult;

pub fn validate_safe_binary_name(bin: &str) -> Result<&str, AppError> {
    let trimmed = bin.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest(
            "Tên lệnh thực thi không hợp lệ".into(),
        ));
    }
    let file_name = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    if matches!(
        file_name.as_str(),
        "sh" | "bash"
            | "dash"
            | "zsh"
            | "ash"
            | "cmd"
            | "cmd.exe"
            | "powershell"
            | "powershell.exe"
            | "pwsh"
    ) {
        return Err(AppError::BadRequest(format!(
            "Cấm gọi trình thông dịch shell trực tiếp: {trimmed}"
        )));
    }
    Ok(trimmed)
}

pub fn validate_block_device_path(dev: &str) -> Result<String, AppError> {
    let trimmed = dev.trim();
    if !trimmed.starts_with("/dev/") || trimmed.len() <= 5 || trimmed.contains("..") {
        return Err(AppError::BadRequest(format!(
            "Đường dẫn thiết bị khối không hợp lệ: {trimmed}"
        )));
    }
    if !trimmed[5..]
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-'))
    {
        return Err(AppError::BadRequest(format!(
            "Tên thiết bị chứa ký tự không hợp lệ: {trimmed}"
        )));
    }
    Ok(trimmed.to_string())
}

pub async fn run_command_safe(
    bin: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<CommandResult, AppError> {
    run_command_with_env(bin, args, false, &[], timeout).await
}

pub async fn run_command_with_env(
    bin: &str,
    args: &[&str],
    clear_env: bool,
    extra_env: &[(&str, &str)],
    timeout: Duration,
) -> Result<CommandResult, AppError> {
    let safe_bin = validate_safe_binary_name(bin)?;
    let mut cmd = Command::new(safe_bin);
    if clear_env {
        cmd.env_clear();
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| AppError::BadGateway(format!("Lệnh '{safe_bin}' vượt quá thời gian chờ")))?
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                AppError::NotFound(format!("Không tìm thấy công cụ '{safe_bin}' trên hệ thống"))
            } else {
                AppError::Internal(format!("Lỗi chạy lệnh '{safe_bin}': {err}"))
            }
        })?;

    Ok(CommandResult {
        exit_code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

pub fn spawn_piped_async_child(
    bin: &str,
    args: &[String],
) -> Result<tokio::process::Child, AppError> {
    let safe_bin = validate_safe_binary_name(bin)?;
    let mut cmd = Command::new(safe_bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            AppError::NotFound(format!("Không tìm thấy công cụ '{safe_bin}' trên hệ thống"))
        } else {
            AppError::Internal(format!("Lỗi khởi chạy '{safe_bin}': {err}"))
        }
    })
}

pub fn run_command_sync(
    bin: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<CommandResult, AppError> {
    let safe_bin = validate_safe_binary_name(bin)?;
    let mut child = std::process::Command::new(safe_bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                AppError::NotFound(format!("Không tìm thấy công cụ '{safe_bin}' trên hệ thống"))
            } else {
                AppError::Internal(format!("Lỗi chạy lệnh '{safe_bin}': {err}"))
            }
        })?;

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(AppError::BadGateway(format!(
                        "Lệnh '{safe_bin}' vượt quá thời gian chờ"
                    )));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => {
                let _ = child.kill();
                return Err(AppError::Internal(format!(
                    "Lỗi chờ tiến trình '{safe_bin}': {err}"
                )));
            }
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|err| AppError::Internal(format!("Lỗi đọc kết quả '{safe_bin}': {err}")))?;

    Ok(CommandResult {
        exit_code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

pub fn run_command_status_sync(bin: &str, args: &[&str], timeout: Duration) -> bool {
    run_command_sync(bin, args, timeout)
        .map(|res| res.exit_code == Some(0))
        .unwrap_or(false)
}

pub fn run_command_inherit_sync(bin: &str, args: &[&str]) -> Result<i32, AppError> {
    let safe_bin = validate_safe_binary_name(bin)?;
    let status = std::process::Command::new(safe_bin)
        .args(args)
        .stdin(Stdio::null())
        .status()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                AppError::NotFound(format!("Không tìm thấy công cụ '{safe_bin}' trên hệ thống"))
            } else {
                AppError::Internal(format!("Lỗi chạy lệnh '{safe_bin}': {err}"))
            }
        })?;
    Ok(status.code().unwrap_or(1))
}

pub fn spawn_detached_process(bin: &Path, args: &[&str]) -> Result<(), AppError> {
    let bin_str = bin.to_string_lossy();
    validate_safe_binary_name(&bin_str)?;
    std::process::Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| {
            AppError::Internal(format!("Không thể khởi chạy '{}': {err}", bin.display()))
        })
}
