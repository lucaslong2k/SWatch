# SWatch NVR Core (`v1.0.3`)

**SWatch** là hệ thống đầu ghi hình **NVR / VMS tự lưu trữ viết 100% Pure Rust**, đóng gói thành **1 tệp thực thi Linux duy nhất** (nhúng sẵn giao diện Web SPA Preact nén `.gz`, **0 FFmpeg**, **0 OpenCV**, **0 OpenSSL**). Thiết kế dành cho cả phần cứng tận dụng (`1 CPU / 1 GB RAM`) lẫn máy chủ đa nhân với lõi ghi hình **100% Zero-Transcode Passthrough**, chịu mất điện đột ngột (**Micro-fMP4 + Crash Recovery**) và vận hành **CLI-first chuẩn Unix**.

[Cài đặt nhanh](#-cài-đặt-nhanh) · [Tham chiếu CLI](#-tham-chiếu-cli--mã-thoát) · [Cập nhật ký số](#-vận-hành--cập-nhật-tự-động) · [Bản phát hành & Ghi chú phiên bản](https://github.com/lucaslong24/SWatch/releases) · [Chính sách bảo mật](./SECURITY.md)

---

## Kiến Trúc & Hiệu Năng Thực Nghiệm (`1 CPU / 1 GB RAM`)

- **Ghi hình 0% Transcode & Chịu mất điện**: Kéo duy nhất 1 phiên RTSP/RTP trên mỗi luồng (`Single-Ingest 1-ra-N` qua `retina`), xả từng GOP Micro-fMP4 (`moof + mdat`) trên luồng I/O tách biệt, tự cắt/phục hồi đoạn ghi dở khi mất điện (`StartupCrashRecovery`), và tự khởi động lại camera nếu kẹt ghi đĩa âm thầm `> 3 phút`.
- **Phát trực tiếp & Xem lại độ trễ thấp**: MSE fMP4 qua WebSocket (tự tách audio G.711 sang WebAudio PCM, kiểm tra H.265 fallback tự động), LL-HLS (Safari), `/api/v1/streams/{id}/live.mp4` cho Native Client, proxy WebRTC WHEP qua `go2rtc` (tùy chọn), Timeline 24h đa camera và xuất MP4 tua mượt tức thì (0 tệp tạm).
- **Dò camera ONVIF 3 tầng & Mạng riêng ảo**: Quét LAN RFC1918, Tailscale/CGNAT (`100.64.0.0/10`) và IPv6 ULA (`fc00::/7`, hỗ trợ hostname `4via6` dạng `192-168-1-61-via-1`), `3702/UDP`, đa cổng ONVIF + 26 chữ ký RTSP theo hãng, PTZ, PullPoint Events, đàm thoại 2 chiều, tự đồng bộ giờ UTC; giám sát nguồn AC/Pin (`/sys/class/power_supply`), nhiệt độ CPU, S.M.A.R.T ổ đĩa, thẻ bảo vệ `.swatch_volume_meta` và sàn an toàn **OS Disk Safety Floor**.
- **An ninh & Vòng đời một nguồn sự thật**: Quản lý tập trung qua `/var/lib/swatch/install-manifest.json`; tự động cập nhật ký số **Ed25519 khóa kép** + tách biệt đặc quyền qua `swatch-apply.{path,service}` (0 `sudoers`); cấm `?token=`/`?api_key=` trên URL (chỉ dùng cookie `HttpOnly`, header `Authorization`/`X-API-Key` hoặc vé 1 lần `?ticket=` hạn `30s`).

### Số đo thực nghiệm trên `1 CPU / 1 GB RAM` (`aarch64`, 4 luồng RTSP `1080p` 15 fps)

| Hạng mục | Kết quả đo thực tế (`v1.0.0`) | Ghi chú |
| :--- | :--- | :--- |
| Kích thước binary `swatch` | **`9,16 MiB`** (`9.603.288 B`) | Đã nhúng trọn giao diện Web SPA `.gz` |
| Nhàn rỗi ổn định (`0` camera) | **`0,10% CPU`** · `~28 MB RSS` · **`7,04` wakeup/s** | Gộp bộ hẹn giờ nền `5 s`, `0` threadpool `rayon` |
| Ghi hình `4×1080p` (tắt Luma) | **`1,10% CPU`** · `~44 MB RSS` · `209,82` wakeup/s | `1` phiên RTSP duy nhất / camera |
| Phát hiện chuyển động Luma `16×16` | **`+0,55% CPU`** (`1,70%` tổng, `42` ảnh `640×360` / `20 s`) | Cô lập `Semaphore` + `spawn_blocking` + timeout `2,5 s` |
| Khoảng hở ghi hình khi restart (`4×1080p`) | **`p50 = 2,06 s`** · **`p95 = 3,79 s`** | Dừng camera song song (`<= 1,8 s`), `0` phiên RTSP phụ |
| Tải đọc `swatch status --json` (`1 req/s`) | `20/20 OK` · **`0` write FDs** · **`0` `SQLITE_BUSY`** | `p50 = 20 ms`, `p95 = 21,8 ms`, daemon `1,00% CPU` |

---

## Cài Đặt Nhanh

### Yêu cầu hệ thống
- **Hệ điều hành**: Linux sử dụng `glibc >= 2.31` có `systemd` (Debian 11+, Ubuntu 20.04+, Raspberry Pi OS Bullseye+, Fedora/Rocky/Alma 9+, Arch Linux). *Không hỗ trợ Alpine/musl và Windows.*
- **Kiến trúc hỗ trợ chính thức**: `x86_64`, `aarch64` (`arm64`), `armv7` (`armhf`).

### Cài đặt 1 dòng trên Linux
```bash
curl -fsSL https://raw.githubusercontent.com/lucaslong24/SWatch/main/deploy/install.sh | sudo bash
```

Kịch bản `deploy/install.sh` là bootstrap mỏng: kiểm tra điều kiện tối thiểu, tải `swatch-linux-<arch>` kèm `SHA256SUMS` + `SHA256SUMS.sig`, kiểm tra mã băm/chữ ký rồi chuyển giao toàn bộ quy trình cài đặt cho `swatch install --verify-bootstrap`.

### Cài đặt tùy chỉnh (xem trước, chọn ổ lưu video, cài tự động không TTY)
```bash
# Kiểm tra kế hoạch cài đặt không ghi đĩa
sudo ./swatch install --dry-run --port 8080 --recordings-dir /mnt/hdd1/recordings

# Cài đặt tự động không tương tác (tài khoản admin khóa cho tới khi đặt mật khẩu)
sudo ./swatch install --yes --port 8080 --recordings-dir /mnt/hdd1/recordings
sudo swatch passwd admin
```

- **Có TTY**: sinh mật khẩu ngẫu nhiên 16 ký tự in **đúng 1 lần** (không lưu vào log/`journald`) và buộc đổi mật khẩu ở lần đăng nhập Web đầu tiên.
- **Nhật ký & Hoàn tác**: mọi bước cài được ghi vào `/var/log/swatch/install-YYYYmmdd-HHMMSS.log` (xem lại qua `swatch logs --install`); gặp lỗi giữa chừng sẽ tự động hoàn tác sạch.

### Docker (NAS / Homelab)
```bash
cd deploy
docker compose up -d
```

Sử dụng `network_mode: host` để thông ONVIF WS-Discovery LAN (`3702/UDP`). Trong môi trường container, nâng cấp bằng `docker compose pull && docker compose up -d`.

### Nâng cấp từ `v1.0.1` lên `v1.0.2` (giữ nguyên dữ liệu & cấu hình)
- Lược đồ cơ sở dữ liệu (`schema_version = 3`) và `/var/lib/swatch/install-manifest.json` từ `v1.0.1` tương thích trực tiếp với `v1.0.2` (không cần migration phá hủy, tự sao lưu cấu hình trước khi áp dụng).
- **Qua trình cập nhật ký số `ed25519` có sẵn**:
```bash
swatch update status --json
sudo swatch update check
sudo swatch update apply
# Nếu cần hoàn tác về phiên bản trước (<= 60 giây):
sudo swatch update rollback
```
- **Qua script cài đặt trên máy chủ Linux (`systemd`)**:
```bash
curl -fsSL https://raw.githubusercontent.com/lucaslong24/SWatch/main/deploy/install.sh | sudo bash
```

---

## Tham Chiếu CLI & Mã Thoát

Mọi lệnh đọc (`sw` không đối số, `status`, `info`, `version`, `doctor`, `logs`, `cam ls`, `storage ls`, `storage check`, `user ls`, `config get`, `update status`) mở SQLite **chỉ-đọc (`SQLITE_OPEN_READ_ONLY`)**, không chạy migration và không làm tăng tải dịch vụ ghi hình. Mọi lệnh ghi tự đồng bộ qua API cục bộ khi daemon đang chạy, và chỉ ghi trực tiếp khi daemon đã tắt kèm giữ khóa `flock`.

- **Cờ toàn cục**: `--json` · `-y, --yes` · `--dry-run` · `--data-dir <PATH>` · `-q, --quiet` · `-v, --verbose` · `-h, --help`
- **Quy ước đầu ra**: `stdout` chỉ chứa dữ liệu (`--json` mang `"schema_version": "1.0"`), `stderr` chứa chẩn đoán; tự động tắt màu ANSI khi pipe hoặc đặt `NO_COLOR=1`.

| Lệnh (`swatch` hoặc bí danh `sw`) | Mô tả |
| :--- | :--- |
| `sw` *(không đối số)* | In tóm tắt trạng thái nhanh + gợi ý `sw --help`, thoát ngay mã `0` |
| `sw status [--json]` | Trạng thái dịch vụ, cổng, phần cứng, camera, lưu trữ, bộ cập nhật |
| `sw info [--json]` | Đường dẫn DB WAL, `schema_version`, URL LAN, tài khoản, ổ đĩa |
| `sw version [--json]` | Phiên bản, kiến trúc và phiên bản lược đồ dữ liệu |
| `sw doctor [--preflight] [--json]` | Chẩn đoán hệ thống `PASS`/`WARN`/`FAIL` (thoát `1` nếu có `FAIL`) |
| `sw service start\|stop\|restart\|enable\|disable\|status` | Điều khiển `swatch.service` qua `systemd` |
| `sw logs [-n N] [-f] [--since 1h] [--install\|--update]` | Đọc/theo dõi trực tiếp tệp nhật ký (0 truy vấn SQLite) |
| `sw cam ls\|scan\|probe\|add\|edit\|rm` | Quản lý camera và dò ONVIF/RTSP |
| `sw storage ls\|add\|set-default\|grant\|check` | Quản lý ổ lưu trữ và cấp quyền `sudo sw storage grant "<path>"` |
| `sw user ls` · `sw passwd <user> [--stdin]` | Liệt kê tài khoản / đặt lại mật khẩu và mở khóa đăng nhập |
| `sw config get\|set\|backup\|restore` | Đọc (ẩn secret), sửa, sao lưu và khôi phục cấu hình (`.db` & `.json`) |
| `sw port <1024..65535>` | Đổi cổng Web/API, đồng bộ DB, `swatch.service` và manifest |
| `sw update status\|check\|apply\|rollback\|schedule show\|schedule set` | Quản lý cập nhật ký số `ed25519`, lịch địa phương và hoàn tác |
| `sw install` · `sw repair` · `sw uninstall` · `sw migrate` | Vòng đời cài đặt, sửa chữa, gỡ sạch và di trú lược đồ DB |
| `sw completion bash\|zsh` | Sinh script gợi ý lệnh tự động cho shell |
| `sw release-sign` | Ký số `ed25519` cho 3 binary Linux, sinh `SHA256SUMS`, `.sig`, `latest-manifest.json` |
| `sw start [--host] [--port] [--strict-port]` | Khởi chạy tiến trình máy chủ NVR |

### Bảng mã thoát chuẩn (`0..=6`)

| Mã | Hằng số | Ý nghĩa |
| :---: | :--- | :--- |
| `0` | `EXIT_OK` | Thành công |
| `1` | `EXIT_GENERAL_ERROR` | Lỗi vận hành chung hoặc `doctor` / `storage check` có mục `FAIL` |
| `2` | `EXIT_USAGE_ERROR` | Sai cú pháp, thiếu tham số hoặc giá trị cờ không hợp lệ |
| `3` | `EXIT_SERVICE_UNAVAILABLE` | Cơ sở dữ liệu chưa khởi tạo hoặc dịch vụ nền không phản hồi |
| `4` | `EXIT_PERMISSION_DENIED` | Thiếu quyền `root`/`sudo` cho thao tác hệ thống |
| `5` | `EXIT_CANCELLED_OR_NEEDS_CONFIRM` | Người dùng hủy (`N`) hoặc thiếu `--yes` khi chạy không có TTY |
| `6` | `EXIT_LOCK_BUSY` | Khóa tiến trình hoặc khóa giao dịch `flock` đang được tiến trình khác giữ |

### Kích hoạt gợi ý lệnh tự động (Shell Completion)
```bash
swatch completion bash | sudo tee /etc/bash_completion.d/swatch >/dev/null
# Hoặc cho Zsh:
swatch completion zsh > ~/.zsh/completions/_swatch
```

---

## Vận Hành & Cập Nhật Tự Động

### 1. Chẩn đoán sức khỏe (`swatch doctor`)
```bash
swatch doctor --preflight
swatch doctor --json
```
Kiểm tra: kiến trúc CPU (`x86_64`/`aarch64`/`armv7`), kernel, `glibc >= 2.31` (từ chối `musl`), RAM/swap (`cgroup`), đồng bộ NTP, kho chứng chỉ CA, sàn an toàn đĩa, cổng HTTP, `3702/UDP` & dải UDP WebRTC, tình trạng ổ lưu trữ, kết nối camera, phát hiện kẹt ghi hình âm thầm và công cụ tùy chọn (`ffmpeg`, `smartctl`, `go2rtc` — trả `PASS` khi đã cài hoặc `WARN` khi vắng mặt, không chặn cổng kiểm tra).

### 2. Cập nhật tự động ký số `ed25519` & Tự hoàn tác (`<= 60 s`)
- **Mặc định**: `update_policy = "auto_apply"`, kiểm tra và áp dụng `PATCH`/`MINOR` vào **`00:00` & `12:00` theo giờ địa phương máy chủ** (jitter `0–300 s`). Bản nâng cấp **`MAJOR`** không bao giờ tự áp dụng (`MajorAvailableManualOnly`).
- **Apply Gate**: tự hoãn (`StagedPendingGate`) khi đang ghi sự kiện `events_only` hoặc đang xuất video/đồng bộ S3, thử lại mỗi `15 phút` (trần `24 giờ`).
- **Tách quyền & Rollback**: daemon tải stream xuống `/var/lib/swatch/staged/` và ghi `apply-trigger.json`; `swatch-apply.path` gọi `swatch-apply.service` (`root`) tự xác thực lại `SHA-256` + `ed25519`, tráo nguyên tử giữ bản cũ tại `/usr/local/bin/swatch.prev`, kiểm tra `GET /api/v1/health` và tự hoàn tác trong `<= 60 giây` nếu thất bại.

```bash
swatch update status --json
swatch update schedule show
sudo swatch update schedule set --times 02:00,14:00 --policy auto_apply
sudo swatch update apply
sudo swatch update rollback
```

### 3. Sao lưu tự động & Khôi phục cấu hình
SWatch tự động xoay vòng giữ **7 bản sao lưu cấu hình (`0600`)** tại `<data_dir>/backups/auto-config-<timestamp>.json` (trước mỗi lần cập nhật và hằng ngày khi có thay đổi), đồng thời nhân bản sang `<storage_volume>/.swatch_backups/latest-config-backup.json` trên ổ lưu trữ rời.

```bash
# Sao lưu tức thì ra tệp SQLite độc lập (chỉ-đọc, VACUUM INTO)
sudo swatch config backup /tmp/swatch-backup.db

# Khôi phục từ bản sao lưu SQLite (.db) hoặc bản sao lưu tự động JSON (.json)
sudo swatch config restore /tmp/swatch-backup.db
sudo swatch config restore /var/lib/swatch/backups/auto-config-<timestamp>.json
```

### 4. Sửa chữa & Gỡ cài đặt an toàn (`0` artifact sót)
```bash
# Khôi phục đơn vị systemd, liên kết sw và quyền thư mục từ install-manifest.json
sudo swatch repair --dry-run
sudo swatch repair

# Gỡ phần mềm hệ thống, GIỮ NGUYÊN toàn bộ video, DB và nhật ký
sudo swatch uninstall --yes

# Gỡ sạch 100% phần mềm lẫn dữ liệu theo từng nhóm hoặc toàn bộ (0 artifact sót)
sudo swatch uninstall --yes --purge-logs --purge-db
sudo swatch uninstall --yes --purge-all
```

---

## Xử Lý Sự Cố Thường Gặp

- **Web UI báo `STORAGE_PERMISSION_REQUIRED` (HTTP 403) khi thêm ổ mới**: Chạy lệnh hiển thị trong hộp hướng dẫn (ví dụ `sudo swatch storage grant "/mnt/hdd1/recordings"`) rồi bấm thêm lại. Dịch vụ nền không tự gọi `sudo`.
- **Đăng nhập Web báo tài khoản bị khóa (`403`) sau cài tự động không TTY**: Chạy `sudo swatch passwd admin` để đặt mật khẩu và mở khóa tài khoản.
- **Cảnh báo `Rejected` hoặc `RolledBack` trên Trang Tổng Quan**: Xem chi tiết bằng `swatch update status` và `swatch logs --update`.
- **Camera vẫn báo online nhưng không có đoạn ghi mới**: Chạy `swatch doctor` để xem `recording_stall`; watchdog tự khởi động lại worker camera sau `3 phút` kẹt ghi đĩa.
- **Cổng `8080` bị chiếm**: `swatch install` và `swatch start` tự động chọn cổng trống dự phòng (`8081..=8099`, `18080..=18099`), hoặc đổi chủ động qua `sudo swatch port <cổng>`.

---

## Biên Dịch Từ Mã Nguồn & Tài Liệu

```bash
make build-web      # Build và nén trước Preact SPA (.gz)
make clippy         # Kiểm tra tĩnh 0 cảnh báo
make test           # Chạy toàn bộ 236 bài kiểm thử tự động Rust (kèm 8 bộ kiểm thử Web UI)
make build-release  # Biên dịch binary phát hành độc lập
```

- **Ghi chú phát hành theo từng phiên bản**: Xem trực tiếp tại [GitHub Releases](https://github.com/lucaslong24/SWatch/releases) hoặc tóm tắt ngắn tại [CHANGELOG.md](./CHANGELOG.md).
- **Bảo mật & Chữ ký số**: [SECURITY.md](./SECURITY.md)
- **Giấy phép**: [MIT License](./LICENSE)
