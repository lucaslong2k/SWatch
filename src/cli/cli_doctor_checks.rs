use std::ffi::CStr;
use std::fs::{self, OpenOptions};
use std::net::{TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::hardware_profile::HardwareProfile;
use crate::modules::storage::storage_pool::query_disk_space;
use crate::utils::executable_finder::find_in_path;
use crate::utils::ssrf_guard::is_probe_ip_safe;

use super::cli_doctor::{CheckStatus, DoctorCheck, DoctorContext};
use super::cli_readonly_db::open_readonly_pool_optional;
use super::cli_runner::SYSTEMD_SERVICE_PATH;
use super::cli_runtime_health::read_runtime_health;
use super::cli_runtime_listener::{probe_listener, resolve_effective_listener};
use super::cli_storage_ops::check_storage_volumes;
use super::install_manifest::{ManifestPaths, manifest_path_for, map_system_path};
use super::single_instance_guard::is_daemon_lock_held;

const MIN_GLIBC: (u32, u32) = (2, 31);
const MIN_KERNEL: (u32, u32) = (4, 15);
const MIN_RAM_FAIL_MB: u64 = 256;
const MIN_RAM_WARN_MB: u64 = 512;
const SWAP_ADVISED_BELOW_MB: u64 = 1024;
const MIN_FREE_FAIL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MIN_FREE_WARN_PERCENT: f64 = 10.0;
const DEFAULT_HTTP_PORT: u16 = 8080;
const ONVIF_DISCOVERY_PORT: u16 = 3702;
const DEFAULT_WEBRTC_UDP_RANGE: &str = "50000-50100";
const CAMERA_CONNECT_TIMEOUT: Duration = Duration::from_millis(600);
const MAX_CAMERAS_PROBED: usize = 32;
const OPTIONAL_TOOLS: [(&str, &str, &str); 3] = [
    (
        "ffmpeg",
        "tool_ffmpeg",
        "dự phòng ingest/xuất video (tùy chọn)",
    ),
    (
        "smartctl",
        "tool_smartctl",
        "đọc sức khỏe ổ đĩa SMART (tùy chọn)",
    ),
    ("go2rtc", "tool_go2rtc", "cầu nối WebRTC/WHEP (tùy chọn)"),
];

fn pass(id: &'static str, measured: impl Into<String>, message: &str) -> DoctorCheck {
    DoctorCheck::new(id, CheckStatus::Pass, measured, message, None)
}

fn strict_status(ctx: &DoctorContext) -> CheckStatus {
    if ctx.preflight {
        CheckStatus::Fail
    } else {
        CheckStatus::Warn
    }
}

fn parse_major_minor(raw: &str) -> Option<(u32, u32)> {
    let mut parts = raw.trim().split(|c: char| !c.is_ascii_digit());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

#[cfg(target_env = "gnu")]
fn detect_glibc_version() -> Option<String> {
    let ptr = unsafe { libc::gnu_get_libc_version() };
    if ptr.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned(),
    )
}

#[cfg(not(target_env = "gnu"))]
fn detect_glibc_version() -> Option<String> {
    None
}

fn detect_kernel_release() -> Option<String> {
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut uts) } != 0 {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(uts.release.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}

fn read_swap_total_mb() -> u64 {
    fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|raw| {
            raw.lines()
                .find(|l| l.starts_with("SwapTotal:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
        })
        .map_or(0, |kb| kb / 1024)
}

fn nearest_existing_ancestor(path: &Path) -> PathBuf {
    let mut current = path;
    while !current.exists() {
        match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => current = parent,
            _ => return PathBuf::from("."),
        }
    }
    current.to_path_buf()
}

fn check_root(ctx: &DoctorContext) -> DoctorCheck {
    let measured = format!("euid={}", ctx.euid);
    if ctx.euid == 0 {
        return pass("root", measured, "Đang chạy với quyền root");
    }
    if ctx.preflight {
        DoctorCheck::new(
            "root",
            CheckStatus::Fail,
            measured,
            "Cài đặt hệ thống cần quyền root",
            Some("Chạy lại với: sudo sw doctor --preflight"),
        )
    } else {
        DoctorCheck::new(
            "root",
            CheckStatus::Warn,
            measured,
            "Không chạy bằng root: một số kiểm tra hệ thống chỉ ở mức cơ bản",
            Some("Chạy lại với sudo để kiểm tra đầy đủ quyền hệ thống"),
        )
    }
}

pub fn evaluate_arch_check(arch: &str, preflight: bool) -> DoctorCheck {
    if matches!(arch, "x86_64" | "aarch64" | "arm") {
        pass(
            "cpu_arch",
            arch,
            "Kiến trúc CPU Linux được hỗ trợ chính thức (x86_64, aarch64, armv7)",
        )
    } else {
        DoctorCheck::new(
            "cpu_arch",
            if preflight {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            arch,
            "Kiến trúc CPU nằm ngoài 3 kiến trúc Linux hỗ trợ chính thức (x86_64, aarch64, armv7)",
            Some("Dùng máy Linux x86_64, aarch64 (arm64) hoặc armv7 (armhf)"),
        )
    }
}

fn check_arch(ctx: &DoctorContext) -> DoctorCheck {
    evaluate_arch_check(std::env::consts::ARCH, ctx.preflight)
}

fn check_kernel() -> DoctorCheck {
    if std::env::consts::OS != "linux" {
        return DoctorCheck::new(
            "kernel_version",
            CheckStatus::Fail,
            std::env::consts::OS,
            "SWatch chỉ hỗ trợ chính thức trên hệ điều hành Linux",
            Some("Triển khai trên máy chủ Linux (Debian 11+, Ubuntu 20.04+, Raspberry Pi OS)"),
        );
    }
    let Some(release) = detect_kernel_release() else {
        return DoctorCheck::new(
            "kernel_version",
            CheckStatus::Warn,
            "không rõ",
            "Không đọc được phiên bản kernel",
            None,
        );
    };
    match parse_major_minor(&release) {
        Some(v) if v >= MIN_KERNEL => pass(
            "kernel_version",
            release,
            "Kernel đáp ứng yêu cầu (>= 4.15)",
        ),
        _ => DoctorCheck::new(
            "kernel_version",
            CheckStatus::Warn,
            release,
            "Kernel cũ hơn 4.15 có thể thiếu tính năng cần thiết",
            Some("Nâng cấp hệ điều hành lên bản có kernel >= 4.15"),
        ),
    }
}

fn check_glibc() -> DoctorCheck {
    let Some(version) = detect_glibc_version() else {
        return DoctorCheck::new(
            "glibc_version",
            CheckStatus::Fail,
            "không phải glibc",
            "Hệ thống dùng musl hoặc không xác định được glibc; SWatch yêu cầu glibc >= 2.31",
            Some("Dùng bản phân phối glibc (Debian 11+, Ubuntu 20.04+) thay cho Alpine/musl"),
        );
    };
    match parse_major_minor(&version) {
        Some(v) if v >= MIN_GLIBC => pass(
            "glibc_version",
            version,
            "Thư viện hệ thống glibc đáp ứng yêu cầu (>= 2.31)",
        ),
        _ => DoctorCheck::new(
            "glibc_version",
            CheckStatus::Fail,
            version,
            "glibc cũ hơn 2.31",
            Some("Nâng cấp lên Debian 11+/Ubuntu 20.04+ hoặc bản phân phối có glibc >= 2.31"),
        ),
    }
}

fn check_systemd(ctx: &DoctorContext) -> DoctorCheck {
    if Path::new("/run/systemd/system").is_dir() {
        return pass("systemd", "đang chạy", "systemd là init của hệ thống");
    }
    DoctorCheck::new(
        "systemd",
        strict_status(ctx),
        "không phát hiện",
        "Không tìm thấy systemd; không thể quản lý swatch.service",
        Some("Dùng bản phân phối dùng systemd hoặc chạy `swatch start` thủ công/Docker"),
    )
}

fn check_memory() -> DoctorCheck {
    let hw = HardwareProfile::detect();
    let swap_mb = read_swap_total_mb();
    let measured = format!("RAM {} MB, swap {} MB", hw.ram_total_mb, swap_mb);
    if hw.ram_total_mb < MIN_RAM_FAIL_MB {
        return DoctorCheck::new(
            "ram_swap",
            CheckStatus::Fail,
            measured,
            "RAM (đã tính giới hạn cgroup) quá thấp để chạy ổn định",
            Some("Tăng RAM hoặc nới giới hạn bộ nhớ của cgroup/container"),
        );
    }
    if hw.ram_total_mb < MIN_RAM_WARN_MB
        || (hw.ram_total_mb < SWAP_ADVISED_BELOW_MB && swap_mb == 0)
    {
        return DoctorCheck::new(
            "ram_swap",
            CheckStatus::Warn,
            measured,
            "RAM thấp và chưa có swap; nên bật swap để tránh bị OOM kill",
            Some(
                "Tạo tệp swap 1 GB: sudo fallocate -l 1G /swapfile && sudo mkswap /swapfile && sudo swapon /swapfile",
            ),
        );
    }
    pass("ram_swap", measured, "RAM đủ cho tải ghi hình")
}

fn check_ntp() -> DoctorCheck {
    let synchronized = crate::utils::command_runner::run_command_sync(
        "timedatectl",
        &["show", "-p", "NTPSynchronized", "--value"],
        Duration::from_secs(3),
    )
    .ok()
    .map(|o| o.stdout.trim().to_string());
    let timesync_flag = Path::new("/run/systemd/timesync/synchronized").exists();
    match synchronized.as_deref() {
        Some("yes") => pass("ntp_sync", "đồng bộ", "Đồng hồ hệ thống đã đồng bộ NTP"),
        _ if timesync_flag => pass("ntp_sync", "đồng bộ", "Đồng hồ hệ thống đã đồng bộ NTP"),
        Some("no") => DoctorCheck::new(
            "ntp_sync",
            CheckStatus::Warn,
            "chưa đồng bộ",
            "Đồng hồ chưa đồng bộ NTP: dấu thời gian video có thể lệch",
            Some("Bật đồng bộ giờ: sudo timedatectl set-ntp true"),
        ),
        _ => DoctorCheck::new(
            "ntp_sync",
            CheckStatus::Warn,
            "không xác định",
            "Không xác định được trạng thái đồng bộ NTP",
            Some("Cài chrony hoặc systemd-timesyncd và bật đồng bộ giờ"),
        ),
    }
}

pub(super) fn check_ca_certificates(ctx: &DoctorContext) -> DoctorCheck {
    let loaded = rustls_native_certs::load_native_certs();
    if !loaded.certs.is_empty() {
        return pass(
            "ca_certificates",
            format!("{} chứng chỉ", loaded.certs.len()),
            "Kho chứng chỉ CA hệ thống sẵn sàng cho kết nối TLS",
        );
    }
    DoctorCheck::new(
        "ca_certificates",
        strict_status(ctx),
        "0 chứng chỉ",
        "Thiếu kho CA: không thể kiểm tra/tải bản cập nhật qua HTTPS",
        Some("Cài ca-certificates: sudo apt-get install -y ca-certificates"),
    )
}

fn probe_writable(dir: &Path) -> std::io::Result<()> {
    let probe = dir.join(format!(".swatch-doctor-probe-{}", std::process::id()));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    fs::remove_file(probe)
}

fn check_data_dir_writable(ctx: &DoctorContext) -> DoctorCheck {
    let target = nearest_existing_ancestor(&ctx.data_dir);
    let measured = target.display().to_string();
    match probe_writable(&target) {
        Ok(()) => pass(
            "data_dir_writable",
            measured,
            "Có quyền ghi vào thư mục dữ liệu",
        ),
        Err(e) if ctx.euid != 0 => DoctorCheck::new(
            "data_dir_writable",
            CheckStatus::Warn,
            measured,
            format!("Tài khoản hiện tại không ghi được ({e}); kiểm tra đầy đủ cần root"),
            Some("Chạy lại với sudo hoặc dùng --data-dir thuộc sở hữu của bạn"),
        ),
        Err(e) => DoctorCheck::new(
            "data_dir_writable",
            CheckStatus::Fail,
            measured,
            format!("Không ghi được vào thư mục dữ liệu: {e}"),
            Some("Kiểm tra hệ thống tệp chỉ-đọc hoặc quyền thư mục"),
        ),
    }
}

fn check_disk_floor(ctx: &DoctorContext) -> DoctorCheck {
    let target = nearest_existing_ancestor(&ctx.data_dir);
    let Ok(stats) = query_disk_space(&target) else {
        return DoctorCheck::new(
            "disk_floor",
            CheckStatus::Warn,
            "không đọc được",
            "Không đọc được dung lượng đĩa của thư mục dữ liệu",
            None,
        );
    };
    let measured = format!(
        "{:.1} GB trống ({:.1}%)",
        stats.free_bytes as f64 / 1_073_741_824.0,
        stats.free_percent
    );
    if stats.free_bytes < MIN_FREE_FAIL_BYTES {
        return DoctorCheck::new(
            "disk_floor",
            CheckStatus::Fail,
            measured,
            "Dung lượng trống dưới sàn an toàn 2 GB",
            Some("Giải phóng dung lượng hoặc thêm ổ lưu trữ: sw storage add <path>"),
        );
    }
    if stats.free_percent < MIN_FREE_WARN_PERCENT {
        return DoctorCheck::new(
            "disk_floor",
            CheckStatus::Warn,
            measured,
            "Dung lượng trống dưới 10%",
            Some("Cân nhắc thêm ổ lưu trữ hoặc giảm thời gian lưu giữ"),
        );
    }
    pass("disk_floor", measured, "Dung lượng đĩa vượt sàn an toàn")
}

fn configured_http_port(ctx: &DoctorContext) -> u16 {
    open_readonly_pool_optional(&ctx.data_dir)
        .ok()
        .flatten()
        .and_then(|pool| {
            pool.read(|conn| {
                Ok(conn
                    .query_row(
                        "SELECT value FROM settings WHERE key = 'server_port'",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .ok())
            })
            .ok()
            .flatten()
        })
        .and_then(|raw| raw.trim().parse::<u16>().ok())
        .or_else(|| {
            std::env::var("SWATCH_PORT")
                .ok()
                .and_then(|raw| raw.parse::<u16>().ok())
        })
        .unwrap_or(DEFAULT_HTTP_PORT)
}

fn check_http_port(ctx: &DoctorContext) -> DoctorCheck {
    let db_port = configured_http_port(ctx);
    let listener = resolve_effective_listener(&ctx.data_dir, Some(db_port));
    let port = listener.port;
    let measured = format!("tcp/{port}");
    let reachable = probe_listener(&listener.host, port, Duration::from_millis(300)).is_some();
    if reachable && is_daemon_lock_held(&ctx.data_dir) {
        return pass(
            "http_port",
            measured,
            "Dịch vụ SWatch đang lắng nghe cổng HTTP",
        );
    }
    if reachable {
        return DoctorCheck::new(
            "http_port",
            strict_status(ctx),
            measured,
            "Cổng HTTP đang bị tiến trình khác sử dụng",
            Some("Chọn cổng khác: sw port <1024..65535> (hoặc sw install --port N)"),
        );
    }
    match TcpListener::bind(("0.0.0.0", port)) {
        Ok(_) => pass("http_port", measured, "Cổng HTTP đang rảnh"),
        Err(e) => DoctorCheck::new(
            "http_port",
            strict_status(ctx),
            measured,
            format!("Không thể mở cổng HTTP: {e}"),
            Some("Chọn cổng khác: sw port <1024..65535> hoặc kiểm tra tường lửa"),
        ),
    }
}

fn check_udp_discovery() -> DoctorCheck {
    let measured = format!("udp/{ONVIF_DISCOVERY_PORT}");
    match UdpSocket::bind(("0.0.0.0", ONVIF_DISCOVERY_PORT)) {
        Ok(_) => pass(
            "udp_3702",
            measured,
            "Cổng UDP 3702 (WS-Discovery) sẵn sàng",
        ),
        Err(e) => DoctorCheck::new(
            "udp_3702",
            CheckStatus::Warn,
            measured,
            format!(
                "Cổng UDP 3702 không mở được ({e}); tính năng tự dò camera ONVIF có thể hạn chế"
            ),
            Some("Kiểm tra tiến trình khác dùng UDP 3702 hoặc tường lửa"),
        ),
    }
}

fn configured_webrtc_udp_range(ctx: &DoctorContext) -> String {
    open_readonly_pool_optional(&ctx.data_dir)
        .ok()
        .flatten()
        .and_then(|pool| {
            pool.read(|conn| {
                Ok(conn
                    .query_row(
                        "SELECT value FROM settings WHERE key = 'webrtc_udp_port_range'",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .ok())
            })
            .ok()
            .flatten()
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_WEBRTC_UDP_RANGE.to_string())
}

fn parse_udp_port_range(raw: &str) -> Option<(u16, u16)> {
    let mut parts = raw.split('-').map(str::trim);
    let start: u16 = parts.next()?.parse().ok()?;
    let end: u16 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || start < 1024 || end <= start {
        return None;
    }
    Some((start, end))
}

fn check_webrtc_udp_ports(ctx: &DoctorContext) -> DoctorCheck {
    let raw = configured_webrtc_udp_range(ctx);
    let Some((start, end)) = parse_udp_port_range(&raw) else {
        return DoctorCheck::new(
            "webrtc_udp_ports",
            CheckStatus::Warn,
            raw,
            "Dải cổng UDP media WebRTC không hợp lệ (cần 1024 <= min < max <= 65535)",
            Some("Đặt lại dải cổng hợp lệ: sw config set webrtc_udp_port_range 50000-50100"),
        );
    };
    let measured = format!("udp/{start}-{end}");
    let mid = start + (end - start) / 2;
    let samples = [start, mid, end];
    let available = samples
        .iter()
        .any(|&port| UdpSocket::bind(("0.0.0.0", port)).is_ok());
    if available || is_daemon_lock_held(&ctx.data_dir) {
        return pass(
            "webrtc_udp_ports",
            measured,
            "Dải cổng UDP media WebRTC/WHEP hợp lệ và sẵn sàng",
        );
    }
    DoctorCheck::new(
        "webrtc_udp_ports",
        CheckStatus::Warn,
        measured,
        "Không mở được cổng mẫu trong dải UDP media WebRTC/WHEP",
        Some("Kiểm tra xung đột cổng hoặc tường lửa cho dải UDP WebRTC"),
    )
}

fn check_legacy_conflict(ctx: &DoctorContext) -> DoctorCheck {
    let defaults = ManifestPaths::system_defaults(&ctx.data_dir);
    let has_manifest = manifest_path_for(&ctx.data_dir).is_file();
    let mut found: Vec<String> = defaults
        .legacy_cleanup_paths
        .iter()
        .filter(|p| p.exists())
        .map(|p| p.display().to_string())
        .collect();
    let unit = map_system_path(SYSTEMD_SERVICE_PATH);
    if !has_manifest {
        found.extend(
            [defaults.binary_path, unit]
                .into_iter()
                .filter(|p| p.exists())
                .map(|p| p.display().to_string()),
        );
    }
    if found.is_empty() {
        return pass(
            "legacy_install",
            "không có",
            "Không phát hiện cài đặt cũ gây xung đột",
        );
    }
    DoctorCheck::new(
        "legacy_install",
        CheckStatus::Warn,
        found.join(", "),
        "Phát hiện thành phần cài đặt cũ chưa được quản lý bởi install-manifest.json",
        Some("Chạy `sudo sw install` hoặc `sudo sw repair` để chuẩn hóa"),
    )
}

fn check_optional_tools() -> Vec<DoctorCheck> {
    OPTIONAL_TOOLS
        .iter()
        .map(|(name, id, purpose)| match find_in_path(name) {
            Some(path) => DoctorCheck::new(
                id,
                CheckStatus::Pass,
                path.display().to_string(),
                format!("Đã tìm thấy {name}"),
                None,
            ),
            None => DoctorCheck::new(
                id,
                CheckStatus::Warn,
                "không có",
                format!("Chưa cài {name}: {purpose}"),
                None,
            ),
        })
        .collect()
}

fn check_storage_volumes_health(ctx: &DoctorContext) -> DoctorCheck {
    let Ok(rows) = check_storage_volumes(&ctx.data_dir) else {
        return DoctorCheck::new(
            "storage_volumes",
            CheckStatus::Warn,
            "chưa có dữ liệu",
            "Cơ sở dữ liệu chưa khởi tạo nên chưa kiểm tra được ổ lưu trữ",
            Some("Khởi tạo bằng `sudo sw install` hoặc `sw start`"),
        );
    };
    let failed: Vec<&str> = rows
        .iter()
        .filter(|r| r.status == "FAIL")
        .map(|r| r.name.as_str())
        .collect();
    let warned: Vec<&str> = rows
        .iter()
        .filter(|r| r.status == "WARN")
        .map(|r| r.name.as_str())
        .collect();
    let measured = format!("{} volume", rows.len());
    if !failed.is_empty() {
        return DoctorCheck::new(
            "storage_volumes",
            CheckStatus::Fail,
            measured,
            format!("Ổ lưu trữ lỗi: {}", failed.join(", ")),
            Some(
                "Chạy `sw storage check` để xem chi tiết và `sudo sw storage grant <path>` để cấp quyền",
            ),
        );
    }
    if !warned.is_empty() {
        return DoctorCheck::new(
            "storage_volumes",
            CheckStatus::Warn,
            measured,
            format!("Ổ lưu trữ sắp chạm sàn an toàn: {}", warned.join(", ")),
            Some("Thêm ổ lưu trữ hoặc giải phóng dung lượng"),
        );
    }
    pass("storage_volumes", measured, "Mọi ổ lưu trữ sẵn sàng ghi")
}

fn check_camera_connectivity(ctx: &DoctorContext) -> DoctorCheck {
    let cameras: Vec<(String, String, u16)> = open_readonly_pool_optional(&ctx.data_dir)
        .ok()
        .flatten()
        .and_then(|pool| {
            pool.read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT name, ip_address, rtsp_port FROM cameras WHERE enabled = 1 ORDER BY id ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)? as u16))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .ok()
        })
        .unwrap_or_default();
    if cameras.is_empty() {
        return pass(
            "camera_connectivity",
            "0 camera",
            "Chưa có camera bật nào để kiểm tra kết nối",
        );
    }
    let probed: Vec<&(String, String, u16)> = cameras.iter().take(MAX_CAMERAS_PROBED).collect();
    let unreachable: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = probed
            .iter()
            .map(|(name, ip, port)| {
                scope.spawn(move || {
                    let clean_host = ip.trim().trim_start_matches('[').trim_end_matches(']');
                    let reachable =
                        (clean_host, *port)
                            .to_socket_addrs()
                            .ok()
                            .is_some_and(|addrs| {
                                addrs
                                    .filter(|addr| is_probe_ip_safe(addr.ip()))
                                    .any(|addr| {
                                        TcpStream::connect_timeout(&addr, CAMERA_CONNECT_TIMEOUT)
                                            .is_ok()
                                    })
                            });
                    (!reachable).then(|| format!("{name} ({clean_host}:{port})"))
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok().flatten())
            .collect()
    });
    let measured = format!(
        "{}/{} camera phản hồi",
        probed.len() - unreachable.len(),
        probed.len()
    );
    if unreachable.is_empty() {
        return pass(
            "camera_connectivity",
            measured,
            "Mọi camera bật đều mở được cổng RTSP",
        );
    }
    DoctorCheck::new(
        "camera_connectivity",
        CheckStatus::Warn,
        measured,
        format!("Camera không phản hồi: {}", unreachable.join(", ")),
        Some("Kiểm tra nguồn, cáp mạng và địa chỉ IP của camera"),
    )
}

fn check_recording_stall(ctx: &DoctorContext) -> DoctorCheck {
    let Some(health) = read_runtime_health(&ctx.data_dir) else {
        return pass(
            "recording_stall",
            "0 camera kẹt ghi hình",
            "Chưa có dữ liệu giám sát kẹt ghi hình (bỏ qua)",
        );
    };
    if health.stalled_cameras.is_empty() {
        return pass(
            "recording_stall",
            "0 camera kẹt ghi hình",
            "Mọi camera ghi liên tục đều ghi dữ liệu xuống đĩa đúng hạn (< 3 phút)",
        );
    }
    let names: Vec<String> = health
        .stalled_cameras
        .iter()
        .map(|c| {
            let label = if c.name.is_empty() {
                format!("#{}", c.camera_id)
            } else {
                c.name.clone()
            };
            format!("{label} ({}s)", c.stalled_secs)
        })
        .collect();
    DoctorCheck::new(
        "recording_stall",
        CheckStatus::Fail,
        format!("{} camera kẹt ghi hình", names.len()),
        format!("Camera ngừng ghi dữ liệu xuống đĩa: {}", names.join(", ")),
        Some(
            "Xem `sw logs -n 200`, kiểm tra camera/ổ đĩa rồi khởi động lại dịch vụ: sudo sw service restart",
        ),
    )
}

pub fn run_all_checks(ctx: &DoctorContext) -> Vec<DoctorCheck> {
    let mut checks = vec![
        check_root(ctx),
        check_arch(ctx),
        check_kernel(),
        check_glibc(),
        check_systemd(ctx),
        check_memory(),
        check_ntp(),
        check_ca_certificates(ctx),
        check_data_dir_writable(ctx),
        check_disk_floor(ctx),
        check_http_port(ctx),
        check_udp_discovery(),
        check_webrtc_udp_ports(ctx),
        check_legacy_conflict(ctx),
    ];
    if !ctx.preflight {
        checks.push(check_storage_volumes_health(ctx));
        checks.push(check_camera_connectivity(ctx));
        checks.push(check_recording_stall(ctx));
    }
    checks.extend(check_optional_tools());
    checks
}
