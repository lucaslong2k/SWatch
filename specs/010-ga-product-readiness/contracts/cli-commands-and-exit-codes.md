# Contract: Giao Diện Dòng Lệnh Unix (`swatch` / `sw`) & Bảng Mã Thoát Chuẩn

**Contract Version**: `1.0.0`  
**Feature**: `010-ga-product-readiness`

---

## 1. Quy Ước Chung Toàn Cục

- **Không TUI / Không Tương Tác Ngầm**:
  - Gọi `swatch` hoặc `sw` không kèm đối số: in tóm tắt trạng thái 5–8 dòng + gợi ý `Chạy 'sw --help' để xem danh sách lệnh.` ra `stdout`, thoát ngay với mã `0` (nếu truy cập đọc thành công).
  - Tuyệt đối không dùng alternate screen, raw mode, menu chọn số, spinner hay ký tự vẽ khung phức tạp.
- **Kênh Xuất Chuẩn & Màu Sắc**:
  - `stdout`: chỉ chứa dữ liệu kết quả (văn bản phẳng hoặc tài liệu JSON hợp lệ duy nhất khi truyền `--json`).
  - `stderr`: toàn bộ thông báo lỗi, cảnh báo, tiến trình chẩn đoán (`--verbose`).
  - Mặc định thuần văn bản; chỉ tô màu ANSI tối thiểu trên từ khóa trạng thái (`OK`/`PASS`/`ACTIVE`, `WARN`, `FAIL`/`ERROR`/`STALLED`) khi `stdout` là TTY **và** biến môi trường `NO_COLOR` không tồn tại (hoặc rỗng) **và** không truyền `--json`.
- **Cờ Chung Toàn Cục**:
  - `--json`: xuất JSON có trường `"schema_version": "1.0"` ổn định cho mọi lệnh đọc.
  - `--yes` / `-y`: tự động xác nhận các thao tác phần mềm hệ thống (lưu ý: **không** tự động xác nhận xóa video/ảnh khi gỡ cài đặt).
  - `--dry-run`: mô phỏng và in danh sách thao tác sẽ thực hiện mà không ghi/sửa hệ thống.
  - `--data-dir <PATH>`: chỉ định thư mục dữ liệu (mặc định ưu tiên `SWATCH_DATA_DIR` → đơn vị dịch vụ → `/var/lib/swatch` → `./data`).
  - `--quiet` / `-q`: ẩn thông báo thông tin phụ, chỉ giữ dữ liệu chính hoặc lỗi nghiêm trọng.
  - `--verbose` / `-v`: bật nhật ký chẩn đoán chi tiết ra `stderr`.
  - `--help` / `-h`: in hướng dẫn sử dụng của lệnh/nhánh lệnh hiện tại ra `stdout` và thoát `0`.
- **Quy Tắc Không Treo Khi Thiếu TTY**:
  - Nếu một lệnh cần xác nhận tương tác mà `stdin` không phải TTY và người gọi không truyền cờ xác nhận tường minh (`--yes`, `--purge-videos`…), lệnh **phải thoát ngay lập tức với mã `5`**, không bao giờ chờ đọc `stdin`.

---

## 2. Bảng Mã Thoát Chuẩn Hóa (Exit Codes)

| Exit Code | Constant Name | Ý Nghĩa & Tình Huống Áp Dụng |
|-----------|---------------|------------------------------|
| `0` | `EXIT_OK` | Thực thi thành công (`doctor` không có mục `FAIL`) |
| `1` | `EXIT_GENERAL_ERROR` | Lỗi thực thi chung, lỗi I/O/mạng/xác thực chữ ký hoặc `swatch doctor` phát hiện ít nhất 1 mục `FAIL` |
| `2` | `EXIT_USAGE_ERROR` | Sai cú pháp lệnh, cờ không hợp lệ hoặc thiếu tham số bắt buộc |
| `3` | `EXIT_SERVICE_UNAVAILABLE` | Dịch vụ nền `swatch` chưa khởi chạy hoặc cơ sở dữ liệu chưa được khởi tạo khi gọi lệnh yêu cầu dịch vụ đang sống |
| `4` | `EXIT_PERMISSION_DENIED` | Thiếu quyền hệ thống (`root` / quyền đọc-ghi thư mục đích); `stderr` luôn in kèm câu lệnh `sudo ...` gợi ý |
| `5` | `EXIT_CANCELLED_OR_NEEDS_CONFIRM` | Người dùng chọn `N` hủy thao tác, hoặc chạy trong môi trường không có TTY mà thiếu cờ xác nhận tường minh |
| `6` | `EXIT_LOCK_BUSY` | Một tiến trình cài đặt / cập nhật / gỡ cài đặt / di trú khác đang giữ khóa độc quyền hệ thống |

---

## 3. Cây Lệnh Chuẩn Hóa

| Nhóm | Cú Pháp Lệnh | Chế Độ Truy Cập DB / Daemon | Hỗ Trợ `--json` |
|------|--------------|-----------------------------|-----------------|
| **Tổng quan** | `sw` (không đối số) \| `sw status` | Đọc chỉ-đọc (`SQLITE_OPEN_READ_ONLY`) + probe cổng cục bộ | Có (`sw status --json`) |
| | `sw info` | Đọc chỉ-đọc + thông tin phần cứng/mạng | Có |
| | `sw version` (hoặc `sw --version` / `-V`) | Thuần bộ nhớ (0 chạm đĩa) | Có |
| | `sw doctor [--preflight]` | Đọc chỉ-đọc + kiểm tra hệ thống/NTP/CA/cổng/kẹt ghi hình | Có |
| **Dịch vụ** | `sw service start\|stop\|restart\|status\|enable\|disable` | Điều khiển `systemd` (`swatch.service`) | `service status --json` |
| | `swatch start [--port N] [--host H] [--strict-port]` | Tiến trình dịch vụ chính (giữ `.swatch.daemon.lock`, mở RW + chạy `schema_version`) | Không (chạy nền) |
| **Nhật ký** | `sw logs [-n N] [-f] [--since <TIME>] [--install] [--update]` | Đọc/theo dõi trực tiếp tệp log (`tail`), **0 truy vấn DB** | Không (luồng log phẳng) |
| **Camera** | `sw cam ls` | Qua API cục bộ nếu daemon chạy, hoặc SQLite chỉ-đọc | Có |
| | `sw cam scan [--subnet CIDR]` \| `sw cam probe <URL>` | Thuần mạng qua `ssrf_guard` (0 chạm DB) | Có |
| | `sw cam add ...` \| `sw cam rm <ID>` \| `sw cam edit <ID> ...` | Qua API cục bộ nếu daemon chạy; chỉ ghi DB trực tiếp khi daemon dừng & giữ khóa | Có |
| **Lưu trữ** | `sw storage ls` \| `sw storage check` | Qua API cục bộ hoặc SQLite chỉ-đọc + kiểm tra quyền/sàn trống | Có |
| | `sw storage add <PATH> [--default]` \| `sw storage set-default <ID>` | Qua API cục bộ (daemon chạy) hoặc ghi trực tiếp khi daemon dừng + đồng bộ `install-manifest.json` | Có |
| | `sw storage grant <PATH>` | Yêu cầu `root`: kiểm định `path_validator`, gán quyền `swatch:swatch`, ghi vào `install-manifest.json` | Có |
| **Tài khoản** | `sw user ls` | SQLite chỉ-đọc | Có |
| | `sw passwd <USERNAME> [--stdin]` | Qua API cục bộ hoặc ghi khi dừng (xóa cờ `must_change_password` & `password_locked`) | Có |
| **Cấu hình** | `sw config get [KEY]` | SQLite chỉ-đọc (ẩn các khóa bí mật nội bộ như `master_enc_key`, `jwt_secret`) | Có |
| | `sw config set <KEY> <VALUE>` | Qua API cục bộ hoặc ghi khi dừng | Có |
| | `sw config backup [--out <FILE>]` \| `sw config restore <FILE> [--yes]` | Xuất/khôi phục trọn bộ cấu hình | Có |
| | `sw port <PORT>` | Cập nhật `server_port` + `install-manifest.json` (khởi động lại dịch vụ nếu đang chạy) | Có |
| **Cập nhật** | `sw update status` \| `sw update check` | Đọc trạng thái / kiểm tra manifest ký số | Có |
| | `sw update apply [--yes]` \| `sw update rollback [--yes]` | Kích hoạt áp dụng gói ký số hoặc lùi về `.prev` | Có |
| | `sw update schedule show` \| `sw update schedule set <HH:MM[,HH:MM]> [--policy auto_apply\|notify_only\|disabled]` | Xem/đặt lịch theo giờ địa phương máy chủ | Có |
| **Vòng đời** | `sw install [--port N] [--data-dir P] [--recordings-dir P] [--yes] [--dry-run] [--no-start] [--skip-deps] [--channel stable]` | Nguồn sự thật cài đặt duy nhất (giữ khóa vòng đời, có giao dịch hoàn tác) | Có |
| | `sw uninstall [--yes] [--dry-run] [--purge-videos] [--purge-media] [--purge-db] [--purge-logs] [--purge-all]` | Gỡ cài đặt theo `install-manifest.json` | Có |
| | `sw repair [--dry-run]` | Phục hồi đơn vị dịch vụ, symlink `sw` và quyền thư mục từ `install-manifest.json` | Có |
| **Phụ trợ** | `sw migrate` \| `sw completion bash\|zsh` | Chạy nâng cấp `schema_version` tường minh / xuất script gợi ý lệnh | `migrate --json` |

---

## 4. Hợp Đồng Lược Đồ JSON Tiêu Biểu (`--json`)

### 4.1. `sw status --json`
```json
{
  "schema_version": "1.0",
  "product_version": "1.0.0",
  "service_state": "active",
  "daemon_reachable": true,
  "listen_port": 8080,
  "data_dir": "/var/lib/swatch",
  "db_schema_version": 3,
  "cameras": {
    "total": 4,
    "enabled": 4,
    "recording": 4,
    "stalled": 0
  },
  "storage": {
    "volumes_count": 2,
    "free_bytes": 412316860416,
    "safety_paused_volumes": 0
  },
  "updater": {
    "policy": "auto_apply",
    "local_timezone": "Asia/Ho_Chi_Minh (+07:00)",
    "check_times_local": ["00:00", "12:00"],
    "pending_version": null
  }
}
```

### 4.2. `sw doctor [--preflight] --json`
```json
{
  "schema_version": "1.0",
  "mode": "runtime",
  "overall": "PASS",
  "summary": { "pass": 11, "warn": 0, "fail": 0 },
  "checks": [
    {
      "id": "glibc_version",
      "status": "PASS",
      "measured": "2.39",
      "message": "Thư viện hệ thống glibc đáp ứng yêu cầu (>= 2.31)",
      "remediation": null
    },
    {
      "id": "recording_stall",
      "status": "PASS",
      "measured": "0 camera kẹt ghi hình",
      "message": "Mọi camera ghi liên tục đều ghi dữ liệu xuống đĩa đúng hạn (< 3 phút)",
      "remediation": null
    }
  ]
}
```
