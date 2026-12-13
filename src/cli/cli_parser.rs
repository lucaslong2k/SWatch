use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::str::FromStr;

use super::cli_cam_ops::{CliCamAddArgs, CliCamEditArgs};
use super::cli_command::{
    CliCommand, CliInvocation, CompletionShell, InstallOptions, LogSource, ServiceAction,
    UninstallOptions,
};
use super::cli_command_tree::find_command;
use super::cli_runner::resolve_default_data_dir;
use super::cli_storage_ops::CliStorageAddArgs;

struct OptionSpec {
    long: &'static str,
    short: Option<char>,
    takes_value: bool,
}

const fn switch(long: &'static str, short: Option<char>) -> OptionSpec {
    OptionSpec {
        long,
        short,
        takes_value: false,
    }
}

const fn value(long: &'static str, short: Option<char>) -> OptionSpec {
    OptionSpec {
        long,
        short,
        takes_value: true,
    }
}

const OPTIONS: &[OptionSpec] = &[
    switch("json", None),
    switch("yes", Some('y')),
    switch("dry-run", None),
    switch("quiet", Some('q')),
    switch("verbose", Some('v')),
    switch("help", Some('h')),
    switch("version", Some('V')),
    switch("follow", Some('f')),
    switch("strict-port", None),
    switch("preflight", None),
    switch("default", None),
    switch("apply-cameras", None),
    switch("install", None),
    switch("update", None),
    switch("stdin", None),
    switch("no-start", None),
    switch("skip-deps", None),
    switch("no-restart", None),
    switch("check", None),
    switch("apply", None),
    switch("purge-videos", None),
    switch("purge-media", None),
    switch("purge-db", None),
    switch("purge-logs", None),
    switch("purge-all", None),
    switch("purge", None),
    switch("delete-videos", None),
    switch("keep-videos", None),
    switch("keep-db", None),
    switch("preserve-db", None),
    switch("enable", None),
    switch("disable", None),
    switch("no-browser", None),
    switch("console", None),
    value("data-dir", None),
    value("host", None),
    value("port", None),
    value("lines", Some('n')),
    value("since", None),
    value("onvif-port", None),
    value("rtsp-port", None),
    value("timeout-ms", None),
    value("name", None),
    value("record-stream", None),
    value("record-mode", None),
    value("username", Some('u')),
    value("password", Some('p')),
    value("output", Some('o')),
    value("recordings-dir", None),
    value("channel", None),
    value("verify-bootstrap", None),
    value("policy", None),
    value("times", None),
    value("subnet", None),
    value("wait-pid", None),
];

const START_OPTION_NAMES: &[&str] = &["host", "port", "strict-port", "wait-pid"];
const DEFAULT_LOG_LINES: usize = 50;
const MAX_LOG_LINES: usize = 5_000;
const DEFAULT_SCAN_TIMEOUT_MS: u64 = 400;
const DEFAULT_RTSP_PORT: u16 = 554;

#[derive(Default)]
struct ParsedArgs {
    positionals: Vec<String>,
    switches: HashSet<&'static str>,
    values: HashMap<&'static str, String>,
}

impl ParsedArgs {
    fn switch(&self, name: &str) -> bool {
        self.switches.contains(name)
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn number<T: FromStr>(&self, name: &str) -> Result<Option<T>, String> {
        self.value(name)
            .map(|raw| {
                raw.parse::<T>()
                    .map_err(|_| format!("Giá trị --{name} không hợp lệ: {raw}"))
            })
            .transpose()
    }

    fn owned(&self, name: &str) -> Option<String> {
        self.value(name).map(ToOwned::to_owned)
    }

    fn has_any(&self, names: &[&str]) -> bool {
        names
            .iter()
            .any(|n| self.switch(n) || self.values.contains_key(n))
    }
}

fn find_option(token: &str) -> Option<&'static OptionSpec> {
    if let Some(long) = token.strip_prefix("--") {
        return OPTIONS.iter().find(|o| o.long == long);
    }
    let mut chars = token.strip_prefix('-')?.chars();
    let short = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    OPTIONS.iter().find(|o| o.short == Some(short))
}

fn tokenize(tokens: &[String]) -> Result<ParsedArgs, String> {
    let mut parsed = ParsedArgs::default();
    let mut i = 0;
    let mut options_ended = false;
    while i < tokens.len() {
        let token = &tokens[i];
        i += 1;
        if options_ended || !token.starts_with('-') || token == "-" {
            parsed.positionals.push(token.clone());
            continue;
        }
        if token == "--" {
            options_ended = true;
            continue;
        }
        let (name_part, inline_value) = match token.split_once('=') {
            Some((n, v)) if token.starts_with("--") => (n, Some(v.to_string())),
            _ => (token.as_str(), None),
        };
        let spec =
            find_option(name_part).ok_or_else(|| format!("Tùy chọn không hợp lệ: {name_part}"))?;
        if !spec.takes_value {
            if inline_value.is_some() {
                return Err(format!("Tùy chọn --{} không nhận giá trị", spec.long));
            }
            parsed.switches.insert(spec.long);
            continue;
        }
        let raw = match inline_value {
            Some(v) => v,
            None => {
                let next = tokens
                    .get(i)
                    .ok_or_else(|| format!("Thiếu giá trị cho --{}", spec.long))?;
                i += 1;
                next.clone()
            }
        };
        parsed.values.insert(spec.long, raw);
    }
    Ok(parsed)
}

fn expect_args(rest: &[&str], min: usize, max: usize, usage: &str) -> Result<(), String> {
    if rest.len() < min {
        return Err(format!("Thiếu tham số. Cách dùng: {usage}"));
    }
    if rest.len() > max {
        return Err(format!(
            "Tham số thừa: {}. Cách dùng: {usage}",
            rest[max..].join(" ")
        ));
    }
    Ok(())
}

fn parse_port_value(raw: &str) -> Result<u16, String> {
    raw.parse::<u16>()
        .ok()
        .filter(|p| *p >= 1024)
        .ok_or_else(|| format!("Cổng không hợp lệ (1024..=65535): {raw}"))
}

fn build_start(parsed: &ParsedArgs) -> Result<CliCommand, String> {
    let env_port = std::env::var("SWATCH_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok());
    Ok(CliCommand::Start {
        host: parsed
            .owned("host")
            .or_else(|| std::env::var("SWATCH_HOST").ok())
            .unwrap_or_else(|| "0.0.0.0".to_string()),
        port: parsed.number::<u16>("port")?.or(env_port),
        strict_port: parsed.switch("strict-port"),
        wait_pid: parsed.number::<u32>("wait-pid")?,
    })
}

fn build_no_command(parsed: &ParsedArgs) -> Result<CliCommand, String> {
    if parsed.switch("help") {
        return Ok(CliCommand::Help { topic: None });
    }
    if parsed.switch("version") {
        return Ok(CliCommand::Version);
    }
    if parsed.has_any(START_OPTION_NAMES) {
        return build_start(parsed);
    }
    Ok(CliCommand::QuickSummary)
}

fn build_logs(parsed: &ParsedArgs) -> Result<CliCommand, String> {
    let source = match (parsed.switch("install"), parsed.switch("update")) {
        (true, true) => return Err("Chỉ được chọn một trong --install hoặc --update".to_string()),
        (true, false) => LogSource::Install,
        (false, true) => LogSource::Update,
        (false, false) => LogSource::Daemon,
    };
    Ok(CliCommand::Logs {
        lines: parsed
            .number::<usize>("lines")?
            .unwrap_or(DEFAULT_LOG_LINES)
            .clamp(1, MAX_LOG_LINES),
        follow: parsed.switch("follow"),
        since: parsed.owned("since"),
        source,
    })
}

fn build_cam_edit(parsed: &ParsedArgs, raw_id: &str) -> Result<CliCommand, String> {
    let camera_id = parse_camera_id(raw_id)?;
    let enabled = match (parsed.switch("enable"), parsed.switch("disable")) {
        (true, true) => return Err("Không thể dùng đồng thời --enable và --disable".to_string()),
        (true, false) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
    };
    let edit = CliCamEditArgs {
        camera_id,
        name: parsed.owned("name"),
        username: parsed.owned("username"),
        password: parsed.owned("password"),
        record_stream: parsed.owned("record-stream"),
        record_mode: parsed.owned("record-mode"),
        enabled,
    };
    if edit.is_empty() {
        return Err("`sw cam edit <id>` cần ít nhất một thay đổi (--name, -u, -p, --record-stream, --record-mode, --enable/--disable)".to_string());
    }
    Ok(CliCommand::CamEdit(edit))
}

fn parse_camera_id(raw: &str) -> Result<i64, String> {
    raw.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| format!("ID camera không hợp lệ: {raw}"))
}

fn build_cam(parsed: &ParsedArgs, rest: &[&str]) -> Result<CliCommand, String> {
    let Some((sub, args)) = rest.split_first() else {
        return Ok(CliCommand::Help {
            topic: Some("cam".to_string()),
        });
    };
    let credentials = || {
        (
            parsed.owned("username").unwrap_or_default(),
            parsed.owned("password").unwrap_or_default(),
        )
    };
    let rtsp_port = parsed
        .number::<u16>("rtsp-port")?
        .unwrap_or(DEFAULT_RTSP_PORT);
    match *sub {
        "ls" | "list" => {
            expect_args(args, 0, 0, "sw cam ls")?;
            Ok(CliCommand::CamLs)
        }
        "scan" => {
            expect_args(args, 0, 1, "sw cam scan [auto|CIDR|dải-IP]")?;
            Ok(CliCommand::CamScan {
                target: parsed
                    .owned("subnet")
                    .or_else(|| args.first().map(|s| (*s).to_string()))
                    .unwrap_or_else(|| "auto".to_string()),
                timeout_ms: parsed
                    .number::<u64>("timeout-ms")?
                    .unwrap_or(DEFAULT_SCAN_TIMEOUT_MS),
            })
        }
        "probe" => {
            expect_args(args, 1, 1, "sw cam probe <ip> -u USER -p PASS")?;
            let (username, password) = credentials();
            Ok(CliCommand::CamProbe {
                ip: args[0].to_string(),
                username,
                password,
                onvif_port: parsed.number::<u16>("onvif-port")?,
                rtsp_port,
            })
        }
        "add" => {
            expect_args(args, 1, 1, "sw cam add <ip|rtsp://...> -u USER -p PASS")?;
            let (username, password) = credentials();
            Ok(CliCommand::CamAdd(CliCamAddArgs {
                target: args[0].to_string(),
                username,
                password,
                name: parsed.owned("name"),
                record_stream: parsed
                    .owned("record-stream")
                    .unwrap_or_else(|| "main".to_string()),
                record_mode: parsed
                    .owned("record-mode")
                    .unwrap_or_else(|| "always".to_string()),
                onvif_port: parsed.number::<u16>("onvif-port")?,
                rtsp_port,
            }))
        }
        "rm" | "del" | "delete" => {
            expect_args(args, 1, 1, "sw cam rm <id>")?;
            Ok(CliCommand::CamRm {
                camera_id: parse_camera_id(args[0])?,
            })
        }
        "edit" => {
            expect_args(args, 1, 1, "sw cam edit <id> [tùy chọn]")?;
            build_cam_edit(parsed, args[0])
        }
        other => Err(format!(
            "Lệnh cam không hợp lệ: '{other}'. Dùng `sw cam --help`."
        )),
    }
}

fn build_storage(parsed: &ParsedArgs, rest: &[&str]) -> Result<CliCommand, String> {
    let Some((sub, args)) = rest.split_first() else {
        return Ok(CliCommand::Help {
            topic: Some("storage".to_string()),
        });
    };
    match *sub {
        "ls" | "list" => {
            expect_args(args, 0, 0, "sw storage ls")?;
            Ok(CliCommand::StorageLs)
        }
        "check" => {
            expect_args(args, 0, 0, "sw storage check")?;
            Ok(CliCommand::StorageCheck)
        }
        "add" => {
            expect_args(args, 1, 1, "sw storage add <path>")?;
            Ok(CliCommand::StorageAdd(CliStorageAddArgs {
                path: args[0].to_string(),
                name: parsed.owned("name"),
                set_default: parsed.switch("default"),
                apply_cameras: parsed.switch("apply-cameras"),
            }))
        }
        "set-default" | "default" => {
            expect_args(args, 1, 1, "sw storage set-default <id|path>")?;
            Ok(CliCommand::StorageSetDefault {
                target: args[0].to_string(),
                apply_cameras: parsed.switch("apply-cameras"),
            })
        }
        "grant" => {
            expect_args(args, 1, 1, "sw storage grant <path>")?;
            Ok(CliCommand::StorageGrant {
                path: args[0].to_string(),
            })
        }
        other => Err(format!(
            "Lệnh storage không hợp lệ: '{other}'. Dùng `sw storage --help`."
        )),
    }
}

fn build_passwd(parsed: &ParsedArgs, rest: &[&str]) -> Result<CliCommand, String> {
    expect_args(rest, 1, 2, "sw passwd <username> [--stdin]")?;
    let from_stdin = parsed.switch("stdin");
    let password = parsed
        .owned("password")
        .or_else(|| rest.get(1).map(|s| (*s).to_string()));
    if from_stdin && password.is_some() {
        return Err("Không thể dùng --stdin cùng mật khẩu truyền trên dòng lệnh".to_string());
    }
    Ok(CliCommand::Passwd {
        username: rest[0].to_string(),
        password,
        from_stdin,
    })
}

fn build_config(parsed: &ParsedArgs, rest: &[&str]) -> Result<CliCommand, String> {
    let Some((sub, args)) = rest.split_first() else {
        return Ok(CliCommand::Help {
            topic: Some("config".to_string()),
        });
    };
    match *sub {
        "get" => {
            expect_args(args, 0, 1, "sw config get [KEY]")?;
            Ok(CliCommand::ConfigGet {
                key: args.first().map(|s| (*s).to_string()),
            })
        }
        "set" => {
            expect_args(args, 2, 2, "sw config set <KEY> <VALUE>")?;
            Ok(CliCommand::ConfigSet {
                key: args[0].to_string(),
                value: args[1].to_string(),
            })
        }
        "backup" => {
            expect_args(args, 0, 1, "sw config backup [--output FILE]")?;
            Ok(CliCommand::ConfigBackup {
                output: parsed
                    .value("output")
                    .or(args.first().copied())
                    .map(PathBuf::from),
            })
        }
        "restore" => {
            expect_args(args, 1, 1, "sw config restore <FILE>")?;
            Ok(CliCommand::ConfigRestore {
                file: PathBuf::from(args[0]),
            })
        }
        other => Err(format!(
            "Lệnh config không hợp lệ: '{other}'. Dùng `sw config --help`."
        )),
    }
}

fn build_update(parsed: &ParsedArgs, rest: &[&str]) -> Result<CliCommand, String> {
    let no_restart = parsed.switch("no-restart");
    let Some((sub, args)) = rest.split_first() else {
        return Ok(if parsed.switch("apply") {
            CliCommand::UpdateApply { no_restart }
        } else if parsed.switch("check") {
            CliCommand::UpdateCheck
        } else {
            CliCommand::UpdateStatus
        });
    };
    match *sub {
        "status" => {
            expect_args(args, 0, 0, "sw update status")?;
            Ok(CliCommand::UpdateStatus)
        }
        "check" => {
            expect_args(args, 0, 0, "sw update check")?;
            Ok(CliCommand::UpdateCheck)
        }
        "apply" => {
            expect_args(args, 0, 0, "sw update apply")?;
            Ok(CliCommand::UpdateApply { no_restart })
        }
        "rollback" => {
            expect_args(args, 0, 0, "sw update rollback")?;
            Ok(CliCommand::UpdateRollback)
        }
        "apply-staged" => {
            expect_args(args, 0, 0, "sw update apply-staged")?;
            Ok(CliCommand::UpdateApplyStaged)
        }
        "schedule" => match args {
            ["show"] => Ok(CliCommand::UpdateScheduleShow),
            ["set", times] => Ok(CliCommand::UpdateScheduleSet {
                times: (*times).to_string(),
                policy: parsed.owned("policy"),
            }),
            ["set"] => {
                let times = parsed.owned("times").ok_or_else(|| {
                    "Cách dùng: sw update schedule set <HH:MM[,HH:MM]> [--policy P] hoặc --times <HH:MM[,HH:MM]>"
                        .to_string()
                })?;
                Ok(CliCommand::UpdateScheduleSet {
                    times,
                    policy: parsed.owned("policy"),
                })
            }
            _ => Err(
                "Cách dùng: sw update schedule show | sw update schedule set <HH:MM[,HH:MM]> [--policy P]"
                    .to_string(),
            ),
        },
        other => Err(format!(
            "Lệnh update không hợp lệ: '{other}'. Dùng `sw update --help`."
        )),
    }
}

fn build_install(parsed: &ParsedArgs, rest: &[&str]) -> Result<CliCommand, String> {
    let verify_bootstrap = match (parsed.value("verify-bootstrap"), rest.first()) {
        (Some(sums), Some(sig)) => Some((PathBuf::from(sums), PathBuf::from(sig))),
        (None, None) => None,
        _ => {
            return Err(
                "Cách dùng: sw install --verify-bootstrap <SHA256SUMS> <SHA256SUMS.sig>"
                    .to_string(),
            );
        }
    };
    Ok(CliCommand::Install(InstallOptions {
        port: parsed.value("port").map(parse_port_value).transpose()?,
        recordings_dir: parsed.value("recordings-dir").map(PathBuf::from),
        no_start: parsed.switch("no-start"),
        skip_deps: parsed.switch("skip-deps"),
        channel: parsed
            .owned("channel")
            .unwrap_or_else(|| "stable".to_string()),
        data_dir: parsed.value("data-dir").map(PathBuf::from),
        verify_bootstrap,
    }))
}

fn build_uninstall(parsed: &ParsedArgs) -> CliCommand {
    let purge_all = parsed.switch("purge-all");
    CliCommand::Uninstall(UninstallOptions {
        purge_videos: purge_all
            || parsed.switch("purge-videos")
            || parsed.switch("purge")
            || parsed.switch("delete-videos"),
        purge_media: purge_all || parsed.switch("purge-media"),
        purge_db: purge_all || parsed.switch("purge-db"),
        purge_logs: purge_all || parsed.switch("purge-logs"),
        keep_db: parsed.switch("keep-db") || parsed.switch("preserve-db"),
    })
}

fn build_completion(rest: &[&str]) -> Result<CliCommand, String> {
    expect_args(rest, 1, 1, "sw completion bash|zsh")?;
    match rest[0] {
        "bash" => Ok(CliCommand::Completion {
            shell: CompletionShell::Bash,
        }),
        "zsh" => Ok(CliCommand::Completion {
            shell: CompletionShell::Zsh,
        }),
        other => Err(format!(
            "Shell không được hỗ trợ: '{other}' (chỉ bash hoặc zsh)"
        )),
    }
}

fn build_service(rest: &[&str]) -> Result<CliCommand, String> {
    expect_args(
        rest,
        1,
        1,
        "sw service start|stop|restart|enable|disable|status",
    )?;
    ServiceAction::from_name(rest[0])
        .map(|action| CliCommand::Service { action })
        .ok_or_else(|| format!("Hành động dịch vụ không hợp lệ: '{}'", rest[0]))
}

fn build_command(parsed: &ParsedArgs) -> Result<CliCommand, String> {
    let Some((head, rest)) = parsed.positionals.split_first() else {
        return build_no_command(parsed);
    };
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    let canonical = match head.as_str() {
        "set-port" => "port",
        "reset-password" => "passwd",
        "backup" | "backup-config" => "backup",
        other => other,
    };
    if parsed.switch("help") {
        return Ok(CliCommand::Help {
            topic: Some(canonical.to_string()),
        });
    }
    match canonical {
        "help" => Ok(CliCommand::Help {
            topic: rest.first().map(|s| (*s).to_string()),
        }),
        "start" => {
            expect_args(&rest, 0, 0, "swatch start")?;
            build_start(parsed)
        }
        "status" => expect_args(&rest, 0, 0, "sw status").map(|()| CliCommand::Status),
        "info" => expect_args(&rest, 0, 0, "sw info").map(|()| CliCommand::Info),
        "version" => expect_args(&rest, 0, 0, "sw version").map(|()| CliCommand::Version),
        "doctor" => {
            expect_args(&rest, 0, 0, "sw doctor [--preflight]").map(|()| CliCommand::Doctor {
                preflight: parsed.switch("preflight"),
            })
        }
        "service" => build_service(&rest),
        "logs" => expect_args(&rest, 0, 0, "sw logs").and_then(|()| build_logs(parsed)),
        "cam" => build_cam(parsed, &rest),
        "storage" => build_storage(parsed, &rest),
        "passwd" => build_passwd(parsed, &rest),
        "user" => match rest.as_slice() {
            [] => Ok(CliCommand::Help {
                topic: Some("user".to_string()),
            }),
            ["ls" | "list"] => Ok(CliCommand::UserLs),
            _ => Err("Cách dùng: sw user ls".to_string()),
        },
        "config" => build_config(parsed, &rest),
        "backup" => {
            expect_args(&rest, 0, 1, "sw config backup [--output FILE]")?;
            Ok(CliCommand::ConfigBackup {
                output: parsed
                    .value("output")
                    .or(rest.first().copied())
                    .map(PathBuf::from),
            })
        }
        "port" => {
            expect_args(&rest, 0, 1, "sw port <1024..65535>")?;
            let raw = parsed
                .owned("port")
                .or_else(|| rest.first().map(|s| (*s).to_string()))
                .ok_or("Thiếu số cổng. Cách dùng: sw port <1024..65535>")?;
            Ok(CliCommand::Port {
                port: parse_port_value(&raw)?,
            })
        }
        "update" => build_update(parsed, &rest),
        "install" => expect_args(&rest, 0, 1, "sw install [--verify-bootstrap SUMS SIG]")
            .and_then(|()| build_install(parsed, &rest)),
        "uninstall" => expect_args(&rest, 0, 0, "sw uninstall").map(|()| build_uninstall(parsed)),
        "repair" => expect_args(&rest, 0, 0, "sw repair").map(|()| CliCommand::Repair),
        "migrate" => expect_args(&rest, 0, 0, "sw migrate").map(|()| CliCommand::Migrate),
        "completion" => build_completion(&rest),
        "release-sign" => Ok(CliCommand::ReleaseSign {
            args: rest.iter().map(|s| (*s).to_string()).collect(),
        }),
        other => Err(match find_command(other) {
            Some(_) => format!("Không thể phân tích lệnh '{other}'"),
            None => {
                format!("Lệnh không hợp lệ: '{other}'. Chạy `sw --help` để xem danh sách lệnh.")
            }
        }),
    }
}

fn try_parse_release_sign_invocation(tokens: &[String]) -> Option<Result<CliInvocation, String>> {
    let mut json = false;
    let mut verbose = false;
    let mut quiet = false;
    let mut assume_yes = false;
    let mut dry_run = false;
    let mut data_dir: Option<PathBuf> = None;
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        match tok {
            "release-sign" => {
                let rest = tokens[i + 1..].to_vec();
                if rest.iter().any(|t| t == "--json") {
                    json = true;
                }
                if rest.iter().any(|t| t == "--help" || t == "-h") {
                    return Some(Ok(CliInvocation {
                        cmd: CliCommand::Help {
                            topic: Some("release-sign".to_string()),
                        },
                        data_dir: data_dir.unwrap_or_else(resolve_default_data_dir),
                        json,
                        verbose,
                        quiet,
                        assume_yes,
                        dry_run,
                    }));
                }
                return Some(Ok(CliInvocation {
                    cmd: CliCommand::ReleaseSign { args: rest },
                    data_dir: data_dir.unwrap_or_else(resolve_default_data_dir),
                    json,
                    verbose,
                    quiet,
                    assume_yes,
                    dry_run,
                }));
            }
            "--json" => json = true,
            "--verbose" | "-v" => verbose = true,
            "--quiet" | "-q" => quiet = true,
            "--yes" | "-y" => assume_yes = true,
            "--dry-run" => dry_run = true,
            "--data-dir" => {
                let Some(val) = tokens.get(i + 1) else {
                    return Some(Err("Thiếu giá trị cho --data-dir".to_string()));
                };
                data_dir = Some(PathBuf::from(val));
                i += 1;
            }
            other if other.starts_with("--data-dir=") => {
                if let Some(val) = other.strip_prefix("--data-dir=") {
                    data_dir = Some(PathBuf::from(val));
                }
            }
            _ => return None,
        }
        i += 1;
    }
    None
}

pub fn parse_cli_invocation(args: &[String]) -> Result<CliInvocation, String> {
    let raw = args.get(1..).unwrap_or_default();
    if let Some(res) = try_parse_release_sign_invocation(raw) {
        return res;
    }
    let parsed = tokenize(raw)?;
    let cmd = build_command(&parsed)?;
    Ok(CliInvocation {
        cmd,
        data_dir: parsed
            .value("data-dir")
            .map(PathBuf::from)
            .unwrap_or_else(resolve_default_data_dir),
        json: parsed.switch("json"),
        verbose: parsed.switch("verbose"),
        quiet: parsed.switch("quiet"),
        assume_yes: parsed.switch("yes"),
        dry_run: parsed.switch("dry-run"),
    })
}

pub fn parse_cli_invocation_with_tty(
    args: &[String],
    _stdin_is_tty: bool,
) -> Result<CliInvocation, String> {
    parse_cli_invocation(args)
}

pub fn parse_cli_args(args: &[String]) -> Result<CliCommand, String> {
    Ok(parse_cli_invocation(args)?.cmd)
}

pub fn parse_cli_args_with_tty(args: &[String], stdin_is_tty: bool) -> Result<CliCommand, String> {
    Ok(parse_cli_invocation_with_tty(args, stdin_is_tty)?.cmd)
}
