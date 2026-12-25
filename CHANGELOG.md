# Changelog

Ghi chú chi tiết từng bản phát hành được đính kèm trực tiếp trên mỗi **GitHub Release & Git Tag** tại [Releases](https://github.com/lucaslong24/SWatch/releases). Tệp này lưu tóm tắt ngắn gọn các mốc phát hành chính theo [Semantic Versioning](https://semver.org/).

## [1.0.3] - 2026-12-25

Bản **1.0.3** sửa lỗi ảnh snapshot xám đều gửi qua Telegram/thông báo và cải tiến thao tác giao diện Web.

### Fixed
- **Snapshot MJPEG không còn lấy mù khung đầu tiên** (`src/modules/streaming/snapshot_service.rs`): một số camera TP-Link/Tapo (`stream8`) phát khung đầu xám đều (chưa phơi sáng) hoặc lệch màu cyan (hỏng một phần) dù luồng chính vẫn rõ. SWatch nay kiểm tra tối đa 5 khung: giải mã JPEG kiểm chứng (`zune-jpeg`), loại khung lỗi giải mã, khung xám/đen/trắng đều (độ lệch chuẩn độ sáng quá thấp) và khung lệch màu bất thường, chọn khung đạt đầu tiên; nếu không khung nào đạt thì dùng khung điểm cao nhất thay vì ảnh xám, chỉ lỗi khi không khung nào giải mã được.

- **Ảnh cảnh báo không còn gửi thumbnail cũ hỏng** (`notification_dispatcher.rs`, `mqtt_bridge.rs`, `telegram_notifier.rs`, `webhook_channel.rs`, `zalo_notifier.rs`): thumbnail sự kiện đã lưu trên đĩa nay phải qua cùng kiểm chứng giải mã + chất lượng khung hình như snapshot mới; ảnh xám đều, lệch màu hoặc lỗi giải mã bị bỏ và chụp snapshot mới đã kiểm chứng thay thế. Mọi đường gửi ảnh cảnh báo (Telegram, Discord, Zalo, webhook, MQTT, đồng bộ cloud và gửi thử kênh) đều qua cổng chất lượng này; không có ảnh đạt thì gửi cảnh báo dạng chữ thay vì ảnh hỏng.

### Changed
- **Giao diện Web tiện thao tác hơn** (`web/src/**`): thanh tìm kiếm + lọc trạng thái camera (tất cả/trực tuyến/ngoại tuyến) ở Live View và trang Camera kèm trạng thái rỗng có nút xoá bộ lọc; phím `F` bật/tắt Kiosk toàn màn hình ở Live View; Tổng quan hiện ảnh chụp nhanh từng camera và xếp camera lỗi/ngoại tuyến lên trước; polish nhất quán viền focus, bóng thẻ, hover, thanh cuộn và tôn trọng `prefers-reduced-motion`. Song ngữ `VI/EN` đầy đủ cho khóa mới.

## [1.0.2] - 2026-12-13

Bản phát hành ổn định **1.0.2** tập trung vào song ngữ đầy đủ `VI/EN`, trình chọn ổ đĩa trực quan, cứng hóa bảo mật & CLI listener, tối ưu hiệu năng cho phần cứng `1 CPU / 1 GB RAM` và hoàn thiện trải nghiệm giao diện Web SPA.

### Added
- **Song ngữ đầy đủ `VI/EN` (`001-full-bilingual-i18n`)**:
  - Mở rộng `ApiResponse` (`src/utils/api_response.rs`) với trường `code` + `params` an toàn, ánh xạ toàn bộ `AppError` sang mã lỗi ổn định (`52` mã chuẩn), bổ sung khóa i18n có cấu trúc cho nhãn gợi ý lưu trữ, chẩn đoán S.M.A.R.T và kết quả gửi thử thông báo (giữ tương thích ngược `message`/`name`/`detail`).
  - Tự động nhận diện ngôn ngữ trình duyệt lần mở đầu (`vi*` → Tiếng Việt, còn lại → English) kèm lưu bền lựa chọn thủ công; bổ sung `errorLocalizer.js`, `statusLocalizer.js`, `preservedTerms.js`, danh mục `779/779` khóa `VI/EN` và cổng kiểm tra tự động `npm run check:i18n` + `tests/i18n_error_contract_test.rs`.
- **Trình chọn ổ đĩa & an toàn tháo nóng (`002-storage-picker-ux`)**:
  - Bổ sung `src/modules/storage/block_device_inspector.rs` (`lsblk -J -b` + fallback `sysinfo`), phát hiện phân vùng hệ điều hành qua `st_dev`, lệnh gắn mẫu POSIX single-quote an toàn cho ổ ngoài chưa gắn, cổng `POST /api/v1/storage/mkdir` và chống ghi nhầm khi rút ổ giữa chừng (`409 ERR_STORAGE_DEVICE_DISCONNECTED` + `expected_dev_id`).
  - Bổ sung `StoragePickerPanel.jsx` và `DiskSafetyBar.jsx` với cảnh báo chủ động ổ hệ điều hành / ổ gần đầy / thiếu quyền ghi kèm lệnh `sudo swatch storage grant '<path>'` một chạm (ẩn khỏi vai trò không phải quản trị viên).
- **Kiểm thử & Cổng chất lượng (`v1.0.2`)**:
  - Bổ sung script kiểm tra tĩnh/unit không phụ thuộc ngoài cho frontend (`npm run lint`, `npm run typecheck`, `npm test` trong `web/scripts/`) và bộ kiểm thử hồi quy `tests/v1_0_2_audit_regression_test.rs`.

### Security
- **Chống SSRF chuyển hướng HTTP & DNS Rebinding** (`src/utils/ssrf_guard.rs`, `src/utils/http_client.rs`, `src/utils/http_stream_download.rs`, `src/modules/discovery/onvif_soap_client.rs`): Hậu kiểm DNS trước khi kết nối, áp dụng `RedirectSsrfPolicy::{OutboundService, CameraProbe}` trên mọi bước chuyển hướng (chặn metadata `169.254.169.254`, loopback, `0.0.0.0`) và tước bỏ `Authorization`/`X-API-Key`/`Cookie` khi đổi origin/scheme/port.
- **Chặt chẽ RBAC API Key & Vé luồng** (`src/middlewares/auth_guard.rs`, `src/modules/auth/stream_ticket_service.rs`, `src/modules/events/event_service.rs`, `src/modules/storage/storage_controller.rs`): Giới hạn quyền `api_key` không vượt quá vai trò hiện tại của chủ sở hữu (`cap_api_key_role`), kiểm tra thu hồi/hết hạn khóa và trạng thái chủ sở hữu khi tiêu thụ `?ticket=`, cho phép vai trò `api_client` phát hành vé luồng giới hạn phạm vi, lọc `camera_id IN (...)` trước `LIMIT` trong truy vấn sự kiện, và ẩn `grant_command`/đường dẫn nhạy cảm khỏi vai trò không phải `admin`.
- **Cứng hóa Updater & Storage TOCTOU** (`src/modules/system/{update_apply_gate.rs,update_binary_swapper.rs,updater_service.rs,system_controller.rs}`, `src/modules/storage/storage_grant.rs`): Chặn hạ cấp phiên bản, xác thực kiến trúc mục tiêu, từ chối symlink và `O_NOFOLLOW` + `create_new(true)` khi kiểm tra ghi/tráo binary, giới hạn xóa tệp chỉ trong thư mục `staged/`, tham số hóa SQL cho `VACUUM INTO ?1` và nhật ký kiểm toán, đặt cờ `; Secure` trên cookie HTTPS và giới hạn bộ nhớ `RateLimiter` (`10_000` mục) + chuẩn hóa địa chỉ IPv4-mapped IPv6 trong `trusted_proxy_extractor.rs`.

### Fixed & Changed
- **Độ chính xác CLI Listener & IPv6** (`src/cli/cli_runtime_listener.rs`, `src/main.rs`, `src/cli/{cli_system_ops.rs,cli_local_daemon_client.rs,cli_doctor_checks.rs,cli_runner.rs}`): Tách tệp trạng thái `runtime-listener.json` độc lập khỏi `runtime-health.json`, báo cáo đúng `listen_host`, `bind_addr`, `local_url`, `lan_url` cho `0.0.0.0`, `::`, `::1` và `--host` tùy chỉnh.
- **Sửa vòng lặp ONVIF PullPoint & Vòng đời Camera** (`src/modules/cameras/{onvif_event_listener.rs,camera_service.rs,ptz_service.rs}`): Bổ sung exponential backoff (`1s..300s`) và kiểm tra SOAP Fault khi `PullMessages`/`Renew` lỗi tức thì, dọn sạch toàn bộ map trạng thái camera trong `AppState` khi xóa, kiểm tra khớp loại luồng `sub_media_hubs` và viết lại `media_xaddr` qua `rewrite_uri_host`.
- **Tối ưu Ghi hình Micro-fMP4, SQLite & Streaming 1-ra-N (`1 CPU / 1 GB RAM`)**:
  - Khắc phục chia tách phân đoạn giả và chèn khoảng lặng G.711 quá mức khi đồng hồ RTP audio nhảy nhịp (`micro_fmp4_writer.rs`), lưu đệm kiểm tra sức khỏe ổ đĩa theo TTL `10s` kết hợp kiểm tra tức thì `st_dev` khi rút ổ, và tạm dừng an toàn `safety_paused` không panic khi gặp `ENOSPC`/`EROFS`.
  - Gom batch xóa phân đoạn trong `fifo_pruner.rs` (1 giao dịch SQLite mỗi lô), cấu hình `wal_autocheckpoint = 500` + `journal_size_limit = 4 MiB` (`sqlite_pool.rs`), thoát pipe deadlock `stderr` trên `ffmpeg_fallback_ingest.rs`, đồng bộ hóa 1 follower duy nhất trong `ll_hls_service.rs`, loại bỏ trùng gói biên nối trên MSE / `live.mp4` / LL-HLS, bỏ polling Luma khi camera offline/lỗi và đưa xử lý JPEG privacy mask / ghi `runtime-health.json` sang `spawn_blocking`.
- **Giao diện Web SPA & Trải nghiệm Di động (`web/src/**`)**:
  - Sửa rò rỉ WebRTC/MSE/WebAudio/WebSocket và xóa sạch bộ nhớ đệm phiên khi đăng xuất; bổ sung trạng thái loading, empty-state CTA và banner lỗi kèm nút Thử lại trên toàn bộ 13 trang và hộp thoại; chuẩn hóa `Escape`/ARIA/`max-h-[90dvh]` trên toàn bộ modal; tối ưu phản hồi `375px` mobile và tách tải lười (`LazyView`) cho các modal nặng (giảm tới `70,7%` kích thước gói `.gz` trang Cameras).
- **Sửa lỗi Sidecar AI Plugin (`plugins/swatch-ai-plugin/server.py`)**: Làm sạch header `Content-Type`, trả `413` khi vượt 16 MiB, kiểm tra `min_confidence` hữu hạn và giải phóng khóa trước khi sleep.

---

## [1.0.1] - 2026-12-06

### Added
- `src/utils/ssrf_guard.rs`, `src/modules/discovery/*`, `src/cli/cli_doctor_checks.rs`: Hỗ trợ đầy đủ hostname chứa dấu gạch ngang và Tailscale `4via6` (VD: `192-168-1-61-via-1`, `*.ts.net`, `*.local`) trong quét mạng, dò ONVIF Tầng 2, dò RTSP 26 hãng Tầng 3 và `swatch doctor`; mở dải CGNAT (`100.64.0.0/10`) và IPv6 ULA (`fc00::/7`) kèm hậu kiểm DNS chống SSRF/IP công cộng; bảo toàn hostname gốc khi camera sau router NAT/`4via6` trả về IP nội bộ trên `GetStreamUri` / `GetSnapshotUri`.
- `web/src/utils/targetClassifier.js`, `web/src/components/{CameraWizardStep1Scan.jsx,CameraOnboardingWizard.jsx,CameraEditModal.jsx,ConfirmActionModal.jsx}`: Ô nhập thông minh 1 chạm tự phân loại địa chỉ/dải IP/hostname/link `rtsp://`; thu gọn biểu mẫu chỉnh sửa camera thành 2 lớp kèm nút `Dò lại tự động` qua `PUT /api/v1/cameras/:id`; hộp thoại xác nhận trước mọi thao tác xóa quản trị.

### Changed
- `web/src/pages/LiveViewPage.jsx`, `web/src/pages/PlaybackPage.jsx`, `web/src/pages/SettingsPage.jsx`, `src/modules/system/system_controller.rs`: Tự động ẩn cụm `WebRTC (Siêu trễ thấp)` và cấu hình NAT/UDP khi chưa kích hoạt `go2rtc` cùng các cờ `ffmpeg_available` / `offsite_s3_enabled`; chọn lưới `1x1`/`2x2`/`3x3` ở Live View, thẻ CTA thêm camera đầu tiên, lối tắt Xem trực tiếp / Xem lại, tua nhanh `-10s`/`+10s`/`Sự kiện tiếp theo` ở Playback.
- `Cargo.toml`, `web/package.json`, `README.md`, `SECURITY.md`, `.gitignore`, `tests/ga_signed_updater_and_rollback_test.rs`: Nâng phiên bản lên `1.0.1`, tinh gọn bảng phiên bản hỗ trợ trong `SECURITY.md`, đưa các tệp/thư mục quy trình nội bộ vào `.gitignore`.

---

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
