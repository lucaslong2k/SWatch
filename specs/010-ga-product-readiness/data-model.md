# Phase 1 Data Model: SWatch 1.0 GA — Sẵn Sàng Sản Phẩm

**Feature**: `010-ga-product-readiness`  
**Date**: 2026-12-05

---

## 1. Sổ Cái Phiên Bản Lược Đồ & Cột Mới Tương Thích Ngược (`swatch.db`)

### 1.1. Bảng Mới `schema_version` (`migrations/0003_ga_lifecycle_and_auth.sql`)

| Column | Type | Constraints | Description |
|--------|------|-------------|-------------|
| `version` | `INTEGER` | `PRIMARY KEY` | Số thứ tự phiên bản migration tăng tuần tự (`1`, `2`, `3`…) |
| `name` | `TEXT` | `NOT NULL` | Định danh tệp migration (ví dụ `0001_initial_schema`, `0002_camera_onvif_events_toggle`, `0003_ga_lifecycle_and_auth`) |
| `applied_at_ms` | `INTEGER` | `NOT NULL` | Thời điểm áp dụng (Unix epoch milliseconds) |
| `checksum_sha256` | `TEXT` | `NOT NULL` | Mã băm `SHA-256` nội dung SQL của bản migration |

- **Quy tắc bất biến**:
  - Chỉ tiến trình `swatch start` (daemon), `swatch install` hoặc lệnh tường minh `swatch migrate` (sau khi giữ khóa `flock`) mới được ghi vào `schema_version`.
  - Khi nâng cấp từ DB `<= 1.7.0` chưa có `schema_version` nhưng đã có bảng `cameras`, bộ di trú tự động đối chiếu trạng thái hiện hữu và chèn bản ghi lịch sử `1` và `2` trước khi chạy bản `3`.
  - Mọi migration mới bắt buộc **chỉ cộng thêm (additive)** có giá trị `DEFAULT` hợp lệ để nếu rollback về binary `N-1`, binary cũ vẫn mở, đọc và ghi DB bình thường.

### 1.2. Cột Bổ Sung Cộng Thêm Trên Bảng `users` (`version = 3`)

| Column | Type | Constraints | Description |
|--------|------|-------------|-------------|
| `must_change_password` | `INTEGER` | `NOT NULL DEFAULT 0` | `1` khi tài khoản quản trị mới tạo lúc cài đặt có TTY cần bắt buộc đổi mật khẩu ở lần đăng nhập Web đầu tiên |
| `password_locked` | `INTEGER` | `NOT NULL DEFAULT 0` | `1` khi cài đặt tự động không có TTY (chưa truyền mật khẩu khởi tạo); từ chối đăng nhập cho tới khi chạy `sudo swatch passwd <user>` |

### 1.3. Khóa Cấu Hình Mới / Cập Nhật Trong Bảng `settings`

| Key | Value Type | Default | Description |
|-----|------------|---------|-------------|
| `update_policy` | `string` | `"auto_apply"` | Chính sách cập nhật: `"auto_apply"` (mặc định bật cho `PATCH` & `MINOR`), `"notify_only"`, `"disabled"` |
| `update_check_times` | `json` | `["00:00","12:00"]` | Mảng các mốc `HH:MM` theo **giờ địa phương máy chủ** (`1..=4` mốc/ngày) |
| `update_last_checked_at_ms` | `integer` | `0` | Mốc thời gian chuẩn (UTC epoch ms) của lần kiểm tra gần nhất để chống chạy trùng sau khởi động lại hoặc đổi DST |
| `auto_backup_last_hash` | `string` | `""` | Mã băm cấu hình của bản sao lưu tự động gần nhất (chỉ tạo bản sao lưu hằng ngày mới khi cấu hình thực sự thay đổi) |
| `auto_backup_last_at_ms` | `integer` | `0` | Thời điểm tạo bản sao lưu cấu hình tự động gần nhất |

---

## 2. Thực Thể Bản Kê Cài Đặt (`InstallManifest` — `/var/lib/swatch/install-manifest.json`)

Nguồn sự thật duy nhất trên đĩa (quyền `0640`, chủ sở hữu `root:swatch` trên hệ thống thật hoặc trong `SWATCH_LIFECYCLE_SANDBOX_DIR`).

```json
{
  "schema_version": 1,
  "installed_version": "1.0.0",
  "installed_at_ms": 1796431200000,
  "updated_at_ms": 1796431200000,
  "server_port": 8080,
  "service_user": "swatch",
  "service_group": "swatch",
  "user_created_by_installer": true,
  "group_created_by_installer": true,
  "paths": {
    "binary_path": "/usr/local/bin/swatch",
    "prev_binary_path": "/usr/local/bin/swatch.prev",
    "symlink_path": "/usr/local/bin/sw",
    "systemd_units": [
      "/etc/systemd/system/swatch.service",
      "/etc/systemd/system/swatch-apply.path",
      "/etc/systemd/system/swatch-apply.service"
    ],
    "legacy_cleanup_paths": [
      "/etc/sudoers.d/swatch-storage"
    ],
    "data_dir": "/var/lib/swatch",
    "staged_update_dir": "/var/lib/swatch/staged",
    "config_backups_dir": "/var/lib/swatch/backups",
    "log_dir": "/var/log/swatch",
    "lock_files": [
      "/var/lib/swatch/.swatch.daemon.lock",
      "/var/lock/swatch-lifecycle.lock"
    ]
  },
  "storage_volumes": [
    {
      "mount_path": "/var/lib/swatch/recordings",
      "is_default": true,
      "backup_mirror_dir": null
    },
    {
      "mount_path": "/mnt/hdd1/swatch",
      "is_default": false,
      "backup_mirror_dir": "/mnt/hdd1/swatch/.swatch_backups"
    }
  ],
  "auto_installed_packages": [
    {
      "manager": "apt",
      "package": "ca-certificates",
      "installed_at_ms": 1796431200000
    }
  ],
  "install_logs": [
    "/var/log/swatch/install-20261205-073000.log"
  ]
}
```

- **Quy tắc xác thực & trạng thái**:
  - Ghi nguyên tử qua tệp tạm `install-manifest.json.tmp` + `sync_all()` + `rename()`.
  - Mọi đường dẫn trong `storage_volumes` và `paths` bắt buộc đi qua `path_validator` (tuyệt đối không bao giờ chấp nhận `/`, `/etc`, `/usr`, `/var`, `/home`, `/root` hoặc thư mục gốc tài khoản người dùng).
  - Trong quá trình cài đặt mới, mỗi bước hoàn tất sẽ đẩy một mục vào danh sách `InstallTransactionStep`; nếu một bước thất bại trước khi chốt cài đặt, trình cài đặt duyệt ngược danh sách này để gỡ bỏ chính xác các tài nguyên vừa tạo rồi xóa cả manifest tạm.

---

## 3. Gói Phát Hành Ký Số & Máy Trạng Thái Cập Nhật (`SignedUpdateManifest` & `UpdaterState`)

### 3.1. `UpdateManifestV2` (`update-manifest.json`)

| Field | Type | Required | Validation Rule |
|-------|------|----------|-----------------|
| `manifest_schema` | `u32` | Yes | `2` |
| `version` | `String` | Yes | Chuẩn `SemVer` (`MAJOR.MINOR.PATCH`), phải lớn hơn `CURRENT_VERSION` khi cập nhật tự động |
| `channel` | `String` | Yes | `"stable"` |
| `published_at` | `String` | Yes | Chuỗi thời gian ISO-8601 |
| `has_db_migration` | `bool` | Yes | Cho biết bản mới có migration trong `schema_version` hay không |
| `changelog_vi` / `changelog_en` | `String` | Yes | Tóm tắt thay đổi |
| `assets` | `Map<ArchKey, SignedAsset>` | Yes | Gồm đúng 3 khóa: `linux-x86_64`, `linux-aarch64`, `linux-armv7` |
| `manifest_sig_ed25519` | `String` | Yes | Chữ ký `ed25519` dạng hex (128 ký tự = 64 byte) ký trên chuỗi chuẩn hóa của manifest |

Trong đó mỗi `SignedAsset` gồm:
- `url`: HTTPS URL tải gói thực thi.
- `size_bytes`: kích thước chính xác (`1 MiB ..= 128 MiB`).
- `sha256`: mã băm hex 64 ký tự.
- `sig_ed25519`: chữ ký `ed25519` hex 128 ký tự ký trực tiếp trên nội dung nhị phân của tệp thực thi (hoặc thông điệp chuẩn `SWATCH-RELEASE-V1:<version>:<arch>:<sha256>`).

### 3.2. Tệp Kích Hoạt & Trạng Thái Cập Nhật (`/var/lib/swatch/staged/`)

- `apply-trigger.json` (ghi nguyên tử bởi daemon sau khi qua `Apply Gate`):
  - `target_version`, `arch`, `staged_binary_path`, `expected_sha256`, `sig_ed25519`, `requested_at_ms`, `deferred_count`, `first_deferred_at_ms`.
- `update-status.json` (cập nhật bởi cả daemon lẫn `swatch-apply.service`, đọc bởi `swatch update status --json` và Web UI):
  - Máy trạng thái chuyển tiếp:
    `Idle → Checking → Downloading → Verifying → SelfTesting → StagedPendingGate → TriggeredRootApply → PostVerifying → Succeeded`
    *(Nhánh lỗi: bất kỳ bước trước `TriggeredRootApply` lỗi → xóa tệp tạm, chuyển `Rejected` / `Failed`; bước `PostVerifying` lỗi quá ngưỡng → khôi phục `.prev`, khởi động lại dịch vụ trong `≤ 60s`, chuyển `RolledBack` kèm `last_error`)*.
- **Quy tắc `Apply Gate`**:
  - Nếu `target.major > current.major`: chuyển sang trạng thái `MajorAvailableManualOnly` (chỉ thông báo, không bao giờ tự ghi `apply-trigger.json`).
  - Nếu đang có camera ghi dở sự kiện `events_only` hoặc tác vụ export/S3 upload đang hoạt động: giữ ở `StagedPendingGate`, hẹn kiểm tra lại cục bộ sau `15 phút`; nếu `now_ms - first_deferred_at_ms >= 86_400_000` (`24 giờ`), cho phép vượt cổng áp dụng ngay và ghi rõ lý do vào nhật ký cập nhật.

---

## 4. Vé Truy Cập Luồng Ngắn Hạn Dùng Một Lần (`StreamTicket`)

Lưu thuần trong bộ nhớ (`RwLock<HashMap<[u8; 32], StreamTicketEntry>>`, giới hạn tối đa `4.096` vé đang chờ để chống làm tràn RAM):

| Field | Type | Constraints | Description |
|-------|------|-------------|-------------|
| `ticket_hash` | `[u8; 32]` | Khóa chính trong bộ nhớ | Băm `SHA-256` của mã vé ngẫu nhiên 256-bit trả cho client |
| `user_id` | `i64` | `> 0` | Định danh người dùng hoặc chủ sở hữu API key tạo vé |
| `role` | `String` | `"admin" \| "operator" \| "viewer"` | Vai trò tại thời điểm cấp vé |
| `api_key_id` | `Option<i64>` | Tùy chọn | Bảo toàn ràng buộc phân quyền theo từng camera (`camera_permissions`) nếu vé được xin bằng API key |
| `scope_path_prefix` | `Option<String>` | Tùy chọn | Giới hạn đường dẫn luồng được phép mở (ví dụ `/api/v1/streams/3/` hoặc `/api/v1/ws/events`) |
| `expires_at_ms` | `i64` | `created_at_ms + 30_000` | Thời hạn sống cứng `30 giây` |

- **Vòng đời**: Khi client kết nối kèm `?ticket=<raw_token>`, `auth_guard` thực hiện lệnh `remove(&hash)` nguyên tử (tiêu hủy ngay ở lần dùng đầu tiên) và kiểm tra `now_ms <= expires_at_ms`. Các vé hết hạn chưa dùng được dọn định kỳ trong nhịp giám sát nền.

---

## 5. Trạng Thái Giám Sát Kẹt Ghi Hình Âm Thầm & Sức Khỏe (`DiagnosticReport` & `StallTracker`)

- **Trên `RecordingIoShared` (mỗi luồng ghi camera)**:
  - `last_disk_write_ms: portable_atomic::AtomicI64` — cập nhật bằng đồng hồ chuẩn mỗi khi mở segment mới, xả cụm GOP `moof + mdat` hoặc đóng segment xuống đĩa.
  - `started_at_ms: portable_atomic::AtomicI64` — thời điểm phiên ghi được khởi chạy (dùng để tính thời gian ân hạn khởi động).
- **Trên bộ giám sát nền (`StallTracker`)**:
  - Camera bị đánh dấu `recording_stalled = true` khi thỏa mãn đồng thời: `enabled == 1`, `record_mode == "always"`, thời điểm hiện tại nằm trong `record_schedule_json`, `!safety_paused`, `now_ms - started_at_ms > 180_000`, và `now_ms - last_disk_write_ms > 180_000` (`3 phút`).
  - Hành động: tự động gọi khởi động lại worker của camera đó (giãn cách tối thiểu `5 phút` giữa hai lần tự khởi động lại cùng một camera), phát cảnh báo sự cố ghi hình và xuất danh sách camera kẹt trong `DiagnosticReport` (`swatch doctor` / `swatch status`).
