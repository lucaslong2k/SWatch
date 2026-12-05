use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

use crate::utils::time_formatter::{unix_from_utc_components, unix_now_secs};

use super::cli_command::LogSource;
use super::cli_exit_codes::{CliError, should_colorize_stdout};
use super::cli_json_output::render_json;
use super::install_manifest::map_system_path;

const MAX_TAIL_BYTES: u64 = 8 * 1024 * 1024;
const FOLLOW_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SYSTEM_LOG_DIR: &str = "/var/log/swatch";

pub struct LogQuery<'a> {
    pub data_dir: &'a Path,
    pub lines: usize,
    pub follow: bool,
    pub since: Option<&'a str>,
    pub source: LogSource,
    pub json: bool,
}

fn newest_matching(dir: &Path, prefix: &str, suffix: &str) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            name.starts_with(prefix) && name.ends_with(suffix)
        })
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.path()))
        })
        .max()
        .map(|(_, path)| path)
}

pub fn resolve_log_files(data_dir: &Path, source: LogSource) -> Vec<PathBuf> {
    let log_dir = map_system_path(SYSTEM_LOG_DIR);
    let candidates = match source {
        LogSource::Daemon => vec![data_dir.join("swatch.log.1"), data_dir.join("swatch.log")],
        LogSource::Install => newest_matching(&log_dir, "install-", ".log")
            .into_iter()
            .collect(),
        LogSource::Update => {
            let sys_pair = [log_dir.join("update.log.1"), log_dir.join("update.log")];
            if sys_pair.iter().any(|p| p.is_file()) {
                sys_pair.to_vec()
            } else {
                vec![data_dir.join("update.log.1"), data_dir.join("update.log")]
            }
        }
    };
    candidates.into_iter().filter(|p| p.is_file()).collect()
}

fn primary_log_path(data_dir: &Path, source: LogSource) -> PathBuf {
    let log_dir = map_system_path(SYSTEM_LOG_DIR);
    match source {
        LogSource::Daemon => data_dir.join("swatch.log"),
        LogSource::Install => newest_matching(&log_dir, "install-", ".log")
            .unwrap_or_else(|| log_dir.join("install.log")),
        LogSource::Update => {
            let sys = log_dir.join("update.log");
            if sys.is_file() {
                sys
            } else {
                data_dir.join("update.log")
            }
        }
    }
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn digits(text: &str, start: usize, len: usize) -> Option<u32> {
    text.get(start..start + len)?.parse::<u32>().ok()
}

pub fn parse_timestamp_prefix(text: &str) -> Option<i64> {
    let year = digits(text, 0, 4)?;
    if text.as_bytes().get(4) != Some(&b'-') || text.as_bytes().get(7) != Some(&b'-') {
        return None;
    }
    let month = digits(text, 5, 2)?;
    let day = digits(text, 8, 2)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hour, minute, second) = match text.as_bytes().get(10) {
        Some(b'T' | b' ') => {
            let hour = digits(text, 11, 2)?;
            let minute = digits(text, 14, 2).unwrap_or(0);
            let second = if text.as_bytes().get(16) == Some(&b':') {
                digits(text, 17, 2).unwrap_or(0)
            } else {
                0
            };
            (hour, minute, second)
        }
        _ => (0, 0, 0),
    };
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(unix_from_utc_components(
        year as i32,
        month,
        day,
        hour,
        minute,
        second,
    ))
}

pub fn parse_since_cutoff(spec: &str, now_secs: i64) -> Result<i64, CliError> {
    let trimmed = spec.trim();
    if let Some(unit) = trimmed.chars().last()
        && let Some(multiplier) = match unit {
            's' => Some(1),
            'm' => Some(60),
            'h' => Some(3_600),
            'd' => Some(86_400),
            _ => None,
        }
        && let Ok(amount) = trimmed[..trimmed.len() - 1].parse::<i64>()
    {
        return Ok(now_secs - amount.max(0) * multiplier);
    }
    parse_timestamp_prefix(trimmed).ok_or_else(|| {
        CliError::usage(format!(
            "Giá trị --since không hợp lệ: '{spec}' (dùng 30s, 10m, 2h, 1d hoặc YYYY-MM-DD[ HH:MM[:SS]])"
        ))
    })
}

fn read_tail_text(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut bytes = Vec::new();
    if len > MAX_TAIL_BYTES {
        file.seek(SeekFrom::Start(len - MAX_TAIL_BYTES))?;
    }
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(if len > MAX_TAIL_BYTES {
        text.split_once('\n')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or_default()
    } else {
        text
    })
}

fn filter_since(lines: Vec<String>, cutoff: Option<i64>) -> Vec<String> {
    let Some(cutoff) = cutoff else {
        return lines;
    };
    let mut keep = true;
    lines
        .into_iter()
        .filter(|line| {
            if let Some(ts) = parse_timestamp_prefix(&strip_ansi(line)) {
                keep = ts >= cutoff;
            }
            keep
        })
        .collect()
}

pub fn collect_log_lines(
    files: &[PathBuf],
    count: usize,
    cutoff: Option<i64>,
) -> Result<Vec<String>, CliError> {
    let mut collected: Vec<String> = Vec::new();
    for path in files {
        let text = read_tail_text(path)
            .map_err(|e| CliError::general(format!("Không đọc được {}: {e}", path.display())))?;
        let mut lines: Vec<String> = text.lines().map(ToOwned::to_owned).collect();
        lines.append(&mut collected);
        collected = lines;
    }
    let filtered = filter_since(collected, cutoff);
    let start = filtered.len().saturating_sub(count);
    Ok(filtered[start..].to_vec())
}

fn follow_file(path: &Path, mut position: u64, strip: bool) {
    let mut stdout = std::io::stdout();
    loop {
        std::thread::sleep(FOLLOW_POLL_INTERVAL);
        let Ok(mut file) = File::open(path) else {
            continue;
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < position {
            position = 0;
        }
        if len == position || file.seek(SeekFrom::Start(position)).is_err() {
            continue;
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            continue;
        }
        position += bytes.len() as u64;
        let text = String::from_utf8_lossy(&bytes);
        let rendered = if strip {
            strip_ansi(&text)
        } else {
            text.into_owned()
        };
        if stdout
            .write_all(rendered.as_bytes())
            .and_then(|()| stdout.flush())
            .is_err()
        {
            return;
        }
    }
}

fn render_lines(lines: &[String]) -> String {
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

pub fn run_logs_command(query: &LogQuery<'_>) -> Result<String, CliError> {
    let count = query.lines.clamp(1, 5_000);
    let cutoff = query
        .since
        .map(|spec| parse_since_cutoff(spec, unix_now_secs()))
        .transpose()?;
    let primary = primary_log_path(query.data_dir, query.source);
    let follow_start = fs::metadata(&primary).map(|m| m.len()).unwrap_or(0);
    let files = resolve_log_files(query.data_dir, query.source);
    let strip = !should_colorize_stdout(query.json);
    let mut lines = collect_log_lines(&files, count, cutoff)?;
    if strip {
        lines = lines.iter().map(|l| strip_ansi(l)).collect();
    }

    if query.json {
        let sources: Vec<String> = files.iter().map(|p| p.display().to_string()).collect();
        return Ok(render_json(&json!({ "sources": sources, "lines": lines }))?);
    }

    if query.follow {
        let mut stdout = std::io::stdout();
        if stdout
            .write_all(render_lines(&lines).as_bytes())
            .and_then(|()| stdout.flush())
            .is_err()
        {
            return Ok(String::new());
        }
        follow_file(&primary, follow_start, strip);
        return Ok(String::new());
    }

    if files.is_empty() {
        return Ok(format!("Chưa có tệp nhật ký tại {}.\n", primary.display()));
    }
    Ok(render_lines(&lines))
}
