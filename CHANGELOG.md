# Changelog

Ghi chú chi tiết từng bản phát hành được đính kèm trực tiếp trên mỗi **GitHub Release & Git Tag** tại [Releases](https://github.com/lucaslong24/SWatch/releases). Tệp này lưu tóm tắt ngắn gọn các mốc phát hành chính theo [Semantic Versioning](https://semver.org/).

## [1.0.1] - 2026-12-13

### Added
- `src/modules/storage/block_device_inspector.rs`, `src/modules/storage/storage_grant.rs`, `src/modules/storage/storage_controller.rs`, `src/lib.rs`, `tests/storage_picker_ux_test.rs`: Bộ kiểm tra thiết bị khối (`lsblk -J` kèm fallback `sysinfo`) nhận diện ổ ngoài/ổ rời đã gắn và chưa gắn (kèm lệnh gắn mẫu POSIX single-quote an toàn), loại hệ tập tin, nhãn đĩa, nhận diện phân vùng hệ điều hành qua `st_dev` và cổng `POST /api/v1/storage/mkdir` tạo thư mục con trực tiếp hỗ trợ đường dẫn có dấu cách kèm chống ghi nhầm khi ổ bị rút giữa chừng (`409 ERR_STORAGE_DEVICE_DISCONNECTED` + `expected_dev_id`).
- `web/src/components/StoragePickerPanel.jsx`, `web/src/components/DiskSafetyBar.jsx`, `web/src/pages/StoragePage.jsx`, `web/src/locales/{vi,en}.js`: Bộ chọn ổ đĩa & thư mục trực quan cho quản trị viên (tự gợi ý tên, tạo thư mục con ngay trong bộ chọn, danh sách ổ ngoài chưa gắn kèm sao chép lệnh gắn một chạm, 3 cảnh báo chủ động cho ổ hệ điều hành / ổ gần đầy / thiếu quyền ghi kèm hộp lệnh cấp quyền `sudo swatch storage grant '<path>'` một chạm trên cả bộ chọn lẫn thẻ vùng lưu trữ hiện có; `770/770` khóa `VI/EN`).
- `web/scripts/checkI18n.mjs`, `web/package.json`, `web/src/utils/preservedTerms.js`, `tests/i18n_error_contract_test.rs`: Cổng kiểm tra tự động chặn cứng (`npm run check:i18n` gắn vào `npm run build` và bài kiểm thử hợp đồng Rust) phát hiện lệch khóa, lệch biến nội suy `{param}`, chuỗi tiếng Việt lọt sang bản `en`, chuỗi hiển thị cứng ngoài danh sách tên riêng chuẩn (`Telegram`, `MQTT`, `S3`, `ONVIF`, `RTSP`...) và lỗi máy chủ thiếu mã lỗi chuẩn.
- `web/src/utils/errorLocalizer.js`, `web/src/utils/statusLocalizer.js`: Tập trung ánh xạ mã lỗi máy chủ (`code` + `params`), trạng thái thiết bị/ổ đĩa/phân đoạn/S.M.A.R.T, vai trò RBAC, chế độ cảnh báo, loại sự kiện và trạng thái cập nhật sang song ngữ `VI/EN`.

### Changed
- `src/utils/api_response.rs`, `src/cli/cli_exit_codes.rs`, `src/cli/cli_storage_ops.rs`, `src/modules/storage/storage_grant.rs`, `src/modules/hardware/smart_disk_monitor.rs`, `src/modules/notifications/notification_controller.rs`: Mở rộng `ApiResponse` với trường `params` an toàn (không chứa bí mật) và bảo đảm 100% phản hồi `AppError` luôn trả mã `code` ổn định (50 mã lỗi chuẩn); bổ sung `label_key`/`label_params` cho nhãn gợi ý ổ đĩa, `message_key`/`message_items` cho chẩn đoán S.M.A.R.T và `detail_key`/`detail_params` cho kết quả gửi thử thông báo (giữ tương thích ngược trường `message`/`name`/`detail`).
- `web/src/utils/i18n.js`, `web/src/state/appStore.js`, `web/src/utils/apiClient.js`, `web/src/locales/{vi,en}.js`, `web/src/components/*`, `web/src/pages/*`: Tự động nhận diện ngôn ngữ trình duyệt lần mở đầu (`vi*` → Tiếng Việt, còn lại → English) kèm lưu bền lựa chọn thủ công; hỗ trợ nội suy `{param}` an toàn (không lộ `{param}` thô); chuẩn hoá 100% nhãn UI, placeholder, tooltip/`aria-label`, toast, gợi ý ổ đĩa và thông báo lỗi trên toàn bộ 60 tệp giao diện Web (`749/749` khóa `VI/EN`).

### Fixed
- `src/utils/ssrf_guard.rs`, `src/modules/discovery/*`, `src/cli/cli_doctor_checks.rs`: Hỗ trợ đầy đủ hostname chứa dấu gạch ngang và Tailscale `4via6` (VD: `192-168-1-61-via-1`, `*.ts.net`, `*.local`) trong quét mạng, dò ONVIF Tầng 2, dò RTSP 26 hãng Tầng 3 và `swatch doctor`; mở dải CGNAT (`100.64.0.0/10`) và IPv6 ULA (`fc00::/7`) kèm hậu kiểm DNS chống SSRF/IP công cộng; bảo toàn hostname gốc khi camera sau router NAT/`4via6` trả về IP nội bộ trên `GetStreamUri` / `GetSnapshotUri`.
- `web/src/pages/EventsPage.jsx`: Ẩn nút `Đẩy lại Cloud` hiện sai trên các sự kiện không bật đồng bộ đám mây (chỉ hiển thị khi trạng thái là `failed`).

### Changed
- `web/src/pages/LiveViewPage.jsx`, `web/src/pages/SettingsPage.jsx`, `web/src/components/CameraWizardAdvancedFields.jsx`, `src/modules/system/system_controller.rs`: Tự động ẩn hoàn toàn cụm `WebRTC (Siêu trễ thấp)`, dòng nhắc `go2rtc` và cấu hình NAT/UDP WebRTC khi chưa kích hoạt `go2rtc`; bổ sung cờ `ffmpeg_available` và `offsite_s3_enabled` để ẩn các bộ thu luồng phụ trợ chưa cài đặt.
- `web/src/utils/targetClassifier.js`, `web/src/components/CameraWizardStep1Scan.jsx`, `web/src/components/CameraOnboardingWizard.jsx`, `web/src/components/CameraEditModal.jsx`, `src/modules/cameras/camera_service.rs`: Ô nhập thông minh 1 chạm tự phân loại địa chỉ/dải IP/hostname/link `rtsp://`; thu gọn biểu mẫu chỉnh sửa camera thành 2 lớp kèm nút `Dò lại tự động` cập nhật địa chỉ/cổng/luồng qua `PUT /api/v1/cameras/:id`.
- `web/src/components/ConfirmActionModal.jsx`, `web/src/pages/*`, `web/src/locales/{vi,en}.js`: Tự chọn lưới `1x1`/`2x2`/`3x3` ở Live View, thẻ CTA thêm camera đầu tiên khi trống, lối tắt 1 chạm Xem trực tiếp / Xem lại, tua nhanh `-10s`/`+10s`/`Sự kiện tiếp theo` ở Playback, hộp thoại xác nhận trước mọi thao tác xóa quản trị và chuẩn hóa 100% nhãn/toast song ngữ `VI/EN` (xóa khóa chết `whepExperimentalNotice`).
- `Cargo.toml`, `web/package.json`, `README.md`, `SECURITY.md`, `.gitignore`, `tests/ga_signed_updater_and_rollback_test.rs`: Nâng phiên bản lên `1.0.1`, tinh gọn bảng phiên bản hỗ trợ trong `SECURITY.md`, đưa các tệp/thư mục quy trình nội bộ vào `.gitignore` và đồng bộ bài kiểm thử đóng gói theo 4 tài liệu gốc công khai.

## [1.0.0] - 2026-12-06

Bản phát hành **1.0.0 GA** đầu tiên trên kênh `stable` cho Linux `glibc >= 2.31` (`x86_64`, `aarch64`, `armv7`).

### Highlights
- Đóng gói 1 binary Pure Rust duy nhất (`9,16 MiB`) nhúng sẵn Preact Web SPA nén `.gz`, ghi hình **Zero-Transcode Micro-fMP4** chịu mất điện và dò camera ONVIF 3 tầng.
- Vận hành **CLI-first chuẩn Unix** (`swatch`/`sw`): 100% lệnh đọc mở SQLite chỉ-đọc (`0` write FDs), hỗ trợ `--json` (`schema_version: "1.0"`), `--dry-run`, mã thoát `0..=6`, `bash`/`zsh` completion và `swatch doctor [--preflight]`.
- Vòng đời một nguồn sự thật qua `install-manifest.json`: `deploy/install.sh` bootstrap mỏng gọi `swatch install` (giao dịch tự hoàn tác, nhật ký `/var/log/swatch/install-*.log`), `swatch repair` và `swatch uninstall` đạt `0` artifact sót trong sandbox.

### Security & Updates
- Cập nhật tự động kênh `stable` lịch giờ địa phương (`00:00` & `12:00` + jitter `0–300 s`), tải luồng thẳng xuống đĩa, xác thực bắt buộc **Ed25519 khóa kép** + `SHA-256`, tráo binary tách quyền qua `swatch-apply.{path,service}` (0 `sudoers`) và tự hoàn tác trong `<= 60 s`.
- Cứng hóa xác thực: khóa tài khoản khi cài không TTY / bắt buộc đổi mật khẩu lần đầu khi cài có TTY; từ chối vô điều kiện `?token=`/`?api_key=` (`401`), hỗ trợ vé 1 lần `?ticket=` (`30 s`); cấp quyền thư mục lưu trữ tường minh bằng `sudo swatch storage grant`.
- Sao lưu cấu hình tự động xoay vòng `7` bản (`0600`) + nhân bản sang ổ lưu trữ rời; khôi phục linh hoạt cả tệp `.db` lẫn `.json`.

### Performance & Reliability
- Xác minh thực nghiệm trên `1 CPU / 1 GB RAM` (`4×1080p` RTSP): nhàn rỗi `0,10% CPU` (`7,04` wakeup/s), ghi `4×1080p` `1,10% CPU` / `~44 MB RSS`, Luma Motion `+0,55% CPU`, khoảng hở ghi hình khi restart `p50 = 2,06 s` / `p95 = 3,79 s` (`0` phiên RTSP phụ).
- Tích hợp `sd_notify` (`WatchdogSec=60`), tự phát hiện và khởi động lại camera kẹt ghi đĩa `> 3 phút` trên cả luồng `main`/`sub`, và triệt tiêu lỗi `MEDIA_ERR_4` khi xem lại video nhiều ngày trước.
- Gỡ bỏ hoàn toàn giao diện TUI, mã/target Windows, nhánh WebRTC thử nghiệm `direct-experimental` và kịch bản gỡ cài đặt rời `deploy/uninstall.sh`.
- Sửa cờ `-inform DER` thừa trên `openssl pkeyutl` trong `deploy/install.sh` và bổ sung `trap` tự dọn thư mục tạm sau khi cài đặt.
