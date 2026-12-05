# Phase 0 Research: SWatch 1.0 GA — Sẵn Sàng Sản Phẩm

**Feature**: `010-ga-product-readiness`  
**Date**: 2026-12-05  
**Basis**: Đối chiếu trực tiếp mã nguồn thực tế (`v1.7.0`), `SWATCH-REVIEW-AND-DIRECTION.md` và `.specify/memory/constitution.md` (`v1.2.0`). Toàn bộ các điểm nghi vấn `[?]` trong bản đánh giá và 9 câu hỏi làm rõ tại `spec.md` đã được xác minh thực tế 100%.

---

## R1. Loại bỏ TUI, Mã Windows & Chuẩn hóa Kiến trúc CLI Thuần Unix (`GA-1`, Nguyên tắc I & VII.a)

- **Decision**:
  1. Xóa hoàn toàn thư mục `src/cli/tui/**` (25 tệp), `src/cli/interactive_menu.rs`, `src/cli/windows_tray.rs`, `tests/tui_state_and_render_test.rs`, phần helper `crossterm` trong `tests/flexible_storage_and_uninstall_test.rs`, và gỡ bỏ 3 crate `ratatui`, `crossterm`, `unicode-width` khỏi `Cargo.toml`.
  2. Gỡ bỏ toàn bộ nhánh `#[cfg(windows)]` / `target_os = "windows"` trên 12 tệp nguồn (`main.rs`, `single_instance_guard.rs`, `cli_parser.rs`, `cli_runner.rs`, `cli_uninstall.rs`, `path_validator.rs`, `storage_grant.rs`, `storage_pool.rs`, `power_supply_monitor.rs`, `update_binary_swapper.rs`, `update_manifest.rs`) và xóa job `build-windows` khỏi `.github/workflows/release.yml`.
  3. Mở rộng bộ phân tích tham số tự viết gọn nhẹ (`src/cli/cli_parser.rs`, không thêm `clap`) để hỗ trợ trọn bộ lệnh chuẩn danh từ–động từ (`status`, `info`, `version`, `doctor`, `service`, `logs`, `cam`, `storage`, `passwd`, `user`, `config`, `port`, `update`, `install`, `uninstall`, `repair`, `migrate`, `completion bash|zsh`), cờ chung (`--yes/-y`, `--dry-run`, `--data-dir`, `--quiet/-q`, `--verbose/-v`, `--json`), bảng mã thoát chuẩn (`0..=6`), và khi gọi `swatch` / `sw` không đối số thì in trạng thái tóm tắt + gợi ý `--help` rồi thoát `0`.
- **Rationale**:
  - Loại bỏ ~6.400 dòng mã TUI + Windows và 3 cây dependency lớn giúp giảm mạnh kích thước binary phát hành (`SC-006`) và xóa bỏ hoàn toàn truy vấn lặp 3 giây của TUI trên máy 1 core / 1 GB RAM.
  - Giữ parser tự viết giúp kiểm soát chính xác mã thoát `2` (sai cú pháp), thông báo tiếng Việt/Anh nhất quán và sinh completion từ bảng định nghĩa lệnh tĩnh mà không làm phình binary.
- **Alternatives considered**:
  - *Giữ TUI sau feature flag Cargo*: Bị loại theo quyết định đã chốt của chủ dự án và Nguyên tắc VII.a của Constitution `v1.2.0`.
  - *Thêm crate `clap` + `clap_complete`*: Bị loại vì kéo thêm ~300–500 KB mã sinh macro không cần thiết trong khi `cli_parser.rs` đã hoạt động ổn định.

---

## R2. Tách Kết Nối SQLite Chỉ-Đọc Cho CLI, Khóa `flock` & Sổ Cái `schema_version` (`GA-1`, `GA-5`, Nguyên tắc VII.b & VII.d)

- **Decision**:
  1. Bổ sung `SqlitePool::open_readonly(data_dir)` (mở `1` kết nối `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`, không tạo thư mục, không tạo file DB mới, không chạy DDL migration). Toàn bộ lệnh đọc CLI (`status`, `info`, `doctor`, `cam ls`, `storage ls`, `user ls`, `config get`, `update status`) bắt buộc dùng `open_readonly` (hoặc gọi HTTP cục bộ vào daemon).
  2. Triển khai khóa tệp cấp nhân Linux (`libc::flock` với `LOCK_EX | LOCK_NB`) tại `src/cli/single_instance_guard.rs`:
     - `<data_dir>/.swatch.daemon.lock`: giữ suốt vòng đời tiến trình `swatch start`.
     - `<lock_dir>/swatch-lifecycle.lock` (`/var/lock/swatch-lifecycle.lock` hoặc trong sandbox): giữ độc quyền khi chạy `install`, `uninstall`, `repair`, `update`, `migrate` hoặc khi CLI thực hiện thao tác ghi lúc daemon đang dừng (kiểm tra chắc chắn `.swatch.daemon.lock` không bị giữ trước khi mở RW).
  3. Tạo mô-đun `src/db/schema_migrator.rs` quản lý bảng `schema_version (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at_ms INTEGER NOT NULL, checksum_sha256 TEXT NOT NULL)`:
     - Tự động nhận diện DB hiện hữu từ bản `<= 1.7.0` (đã có bảng `cameras` và cột `onvif_events_enabled`) để ghi nhận baseline `version = 1` & `version = 2` một cách idempotent mà không phá dữ liệu cũ, sau đó áp dụng tuần tự `0003_ga_lifecycle_and_auth.sql` (`version = 3`: thêm `users.must_change_password INTEGER NOT NULL DEFAULT 0` và `users.password_locked INTEGER NOT NULL DEFAULT 0` — cộng thêm 100%, tương thích ngược hoàn toàn nếu rollback về binary liền trước).
     - Chỉ chạy tại `swatch start`, `swatch install` và lệnh tường minh `swatch migrate`.
- **Rationale**:
  - Khảo sát thực tế xác nhận `SqlitePool::open` hiện luôn mở kết nối RW và chạy `PRAGMA table_info` trên mọi lệnh CLI, còn `single_instance_guard.rs` đang là no-op trên Linux. Dùng `flock` tự động giải phóng khóa ngay cả khi tiến trình bị `kill -9` hoặc mất điện.
- **Alternatives considered**:
  - *Dùng PID file thủ công thay cho `flock`*: Bị loại vì để lại stale lock file khi mất điện đột ngột.
  - *Dùng `PRAGMA user_version` đơn thuần thay cho bảng `schema_version`*: Bị loại vì Nguyên tắc VII.d yêu cầu tường minh bảng `schema_version` có lưu lịch sử và mã kiểm tra từng bản di trú.

---

## R3. Chữ Ký Số `ed25519` Khóa Kép & Tải Luồng Xuống Đĩa Bằng `ring` Sẵn Có (`GA-4`, Nguyên tắc V & VII.d)

- **Decision**:
  1. Khai báo trực tiếp `ring = "0.17"` trong `Cargo.toml` (khảo sát `Cargo.lock` xác nhận `ring v0.17.14` **đã có sẵn** trong cây biên dịch qua `rustls` và `jsonwebtoken` → tăng **0 byte** phụ thuộc mới) để xây dựng `src/utils/ed25519_verifier.rs`.
  2. Nhúng cứng 2 khóa công khai 32-byte (`PRIMARY_RELEASE_PUBKEY_HEX` dùng cho kho bí mật được bảo vệ trên GitHub Actions Release Environment và `BACKUP_OFFLINE_PUBKEY_HEX` do chủ dự án cất giữ ngoại tuyến để ký bản xoay/thu hồi khóa khi cần). Trong môi trường kiểm thử tự động (chỉ kích hoạt khi đặt cờ sandbox/test), cho phép nạp khóa kiểm thử tách biệt để kiểm chứng cả nhánh chữ ký đúng lẫn nhánh từ chối gói không chữ ký/sai chữ ký.
  3. Mở rộng `UpdateManifestDto` bổ sung trường chữ ký `ed25519` cho chính nội dung manifest chuẩn hóa (hoặc tệp `SHA256SUMS.sig` đi kèm) và từng gói `UpdateAssetEntry { url, sha256, sig_ed25519, size_bytes }`, kèm lệnh công cụ phát hành `swatch release-sign` để pipeline CI và công cụ ký ngoại tuyến dùng chung một chuẩn duy nhất.
  4. Bổ sung hàm tải HTTP luồng (`stream_http_to_file` trong `src/utils/http_client.rs`): đọc từng khung dữ liệu `hyper::body::Incoming` (64 KiB), cập nhật đồng thời bộ băm `Sha256` trên luồng và ghi thẳng xuống `/var/lib/swatch/staged/swatch.staged.part` (có giới hạn kích thước trần `128 MiB` và kiểm tra dung lượng đĩa trống trước khi tải), giữ mức tăng RSS RAM `< 2 MiB` trên máy 1 GB.
- **Rationale**:
  - Đáp ứng trọn vẹn `FR-013`, `SC-003` và `GA-4.3` mà không kéo thêm crate mật mã trùng lặp ngoài `ring`.
  - Ký cả manifest/bảng băm lẫn binary ngăn chặn tấn công hạ cấp phiên bản (downgrade attack — từ chối mọi phiên bản `<= CURRENT_VERSION` khi cập nhật tự động).
- **Alternatives considered**:
  - *Thêm crate `ed25519-dalek`*: Tốt nhưng trùng chức năng với `ring v0.17.14` đang có sẵn trong binary.
  - *Gọi công cụ ngoài `openssl` / `minisign`*: Bị loại vì vi phạm Nguyên tắc Ràng buộc Công nghệ (100% Standalone Core, không phụ thuộc công cụ ngoài).

---

## R4. Cặp Đơn Vị `systemd.path` + `systemd.service` (`root`, `oneshot`), Lịch Địa Phương & Khoảng Hở Ghi Hình (`GA-4`, Nguyên tắc VII.d)

- **Decision**:
  1. **Tách biệt đặc quyền tuyệt đối**:
     - Trong `swatch.service` (nhúng trong Rust): chạy `User=swatch`, `Group=swatch`, bật `NoNewPrivileges=true`, bỏ `ReadWritePaths=/usr/local/bin`, thêm `Type=notify`, `NotifyAccess=main`, `WatchdogSec=60`, `Restart=always`, `RestartSec=1`, và xóa bỏ hoàn toàn `/etc/sudoers.d/swatch-storage`.
     - Thêm cặp đơn vị nhúng sẵn `swatch-apply.path` (`PathExists=/var/lib/swatch/staged/apply-trigger.json`) và `swatch-apply.service` (`Type=oneshot`, `User=root`, `ExecStart=/usr/local/bin/swatch update apply-staged --data-dir /var/lib/swatch`):
       - Daemon (`swatch`) chỉ tải luồng, xác thực sơ bộ, chạy `swatch.staged self-test`, kiểm tra `Apply Gate` (chặn `MAJOR`; nếu đang ghi sự kiện `events_only` hoặc đang chạy export/S3 upload thì thử lại cục bộ mỗi `15 phút` tới trần `24 giờ`), tạo bản sao lưu cấu hình tự động, rồi ghi nguyên tử `apply-trigger.json`.
       - `swatch-apply.service` (`root`) đọc gói trong `/var/lib/swatch/staged/`, **tự xác thực lại độc lập `SHA-256` + chữ ký `ed25519`** bằng khóa công khai nhúng trong `/usr/local/bin/swatch` hiện hành, chạy lại `self-test`, sao lưu `/usr/local/bin/swatch -> /usr/local/bin/swatch.prev`, hoán đổi nguyên tử binary mới vào `/usr/local/bin/swatch`, gọi `systemctl restart swatch.service`, và thực hiện **`POST-VERIFY` trong tối đa `40 giây`** (đợi `systemd` báo `active` qua `READY=1` + kiểm tra HTTP cục bộ `/api/v1/health` trả `200 OK`). Nếu thất bại, khôi phục ngay `/usr/local/bin/swatch.prev -> /usr/local/bin/swatch`, khởi động lại dịch vụ và xác nhận phục hồi hoàn tất trong tổng thời gian **`≤ 60 giây`**.
  2. **Lịch đồng hồ địa phương (`00:00` & `12:00`)**:
     - Xây dựng `src/modules/system/update_scheduler.rs` dùng `libc::localtime_r` (đọc trực tiếp múi giờ hệ thống `/etc/localtime` & cờ DST mà không cần crate `chrono`), tính thời điểm lịch kế tiếp từ `update_check_times = ["00:00", "12:00"]` + jitter ngẫu nhiên `0..=300s`, lưu `update_last_checked_at_ms` và áp dụng ngay ở cả `00:00` lẫn `12:00` khi `Apply Gate` cho phép.
  3. **Tối thiểu hóa khoảng hở ghi hình khi restart**:
     - Sửa `src/main.rs` và `camera_service.rs`: khi tắt dịch vụ, gom hợp nhất danh sách camera từ `media_hubs`, `sub_media_hubs` và `onvif_event_workers`, dừng **đồng thời tất cả camera bằng `join_all`** có tổng thời gian chờ cứng `5 giây` (thay vì tuần tự `N × 5s`); kết hợp `RestartSec=1` và khởi động nối lại camera song song ở tiến trình mới.
     - Thực hiện bài đo thực nghiệm ở Giai đoạn 0 (`swatch benchmark` / test harness trên giới hạn 1 CPU / 1 GB RAM, 4 luồng RTSP 1080p giả lập) để ghi nhận số đo baseline trước tối ưu và xác nhận ngân sách `p95 ≤ 10s` (mục tiêu mở rộng `≤ 6s`) sau tối ưu.
- **Rationale**:
  - Ngay cả khi tiến trình `swatch` bị chiếm quyền hoàn toàn, kẻ tấn công cũng không thể ghi vào `/usr/local/bin` và không thể lừa `swatch-apply.service` chạy mã độc vì đơn vị `root` tự xác thực chữ ký `ed25519` trước khi hoán đổi.
- **Alternatives considered**:
  - *Giữ `sudoers` khớp lệnh cố định*: Bị loại vì yêu cầu bỏ `NoNewPrivileges=true` trên tiến trình daemon chính; phương án `systemd.path` cho phép khóa cứng `NoNewPrivileges=true` cho daemon.

---

## R5. Nguồn Sự Thật Duy Nhất Cho Vòng Đời (`swatch install` / `uninstall` / `repair`) & Bản Kê `install-manifest.json` (`GA-2`, `GA-3`, Nguyên tắc VII.c–f)

- **Decision**:
  1. Thu gọn `deploy/install.sh` thành kịch bản bootstrap mỏng (~120 dòng POSIX/bash): kiểm tra quyền `root`, kiến trúc (`x86_64`, `aarch64`, `armv7l`), `glibc >= 2.31`, `systemd`, tự cài `curl`/`ca-certificates` tối thiểu nếu thiếu để tải binary + `SHA256SUMS` + chữ ký, xác thực mã băm, sau đó gọi `exec "$TMP_BIN" install "$@"`. Xóa bỏ hoàn toàn `deploy/uninstall.sh`.
  2. Triển khai trong Rust theo quy tắc 1-1-1:
     - `src/cli/cli_doctor.rs`: thực hiện cả `--preflight` lẫn chẩn đoán runtime (`swatch doctor [--json]`), trả danh sách hạng mục `PASS`/`WARN`/`FAIL` + hướng dẫn sửa (gồm cả kiểm tra kẹt ghi hình âm thầm).
     - `src/cli/install_manifest.rs`: quản lý đọc/ghi nguyên tử `/var/lib/swatch/install-manifest.json` (hỗ trợ ánh xạ toàn bộ gốc hệ thống qua biến môi trường `SWATCH_LIFECYCLE_SANDBOX_DIR`, kế thừa tương thích `SWATCH_UNINSTALL_SANDBOX_DIR`). Mọi lệnh thêm ổ lưu trữ mới (`storage add` / API tạo volume) và sao lưu cấu hình tự động đều cập nhật danh sách đường dẫn volume vào manifest.
     - `src/cli/cli_install.rs`: thực thi cài đặt có nhật ký giao dịch từng bước ghi đồng thời ra màn hình và `/var/log/swatch/install-YYYYmmdd-HHMMSS.log` (đọc lại qua `swatch logs --install`); hỗ trợ `--dry-run`; nếu lỗi ở bất kỳ bước nào sẽ chạy danh sách hành động hoàn tác ngược (undo stack) để khôi phục nguyên trạng máy; khởi tạo tài khoản `admin` theo môi trường TTY (`must_change_password = 1` + in 1 lần cuối cài đặt nếu có TTY; `password_locked = 1` chờ `sudo swatch passwd admin` nếu không có TTY và không truyền mật khẩu).
     - `src/cli/cli_repair.rs`: đọc `install-manifest.json` để khôi phục các tệp đơn vị `systemd`, symlink `sw`, quyền thư mục và chạy `daemon-reload`.
     - Nâng cấp `src/cli/cli_uninstall.rs`: đọc trực tiếp `install-manifest.json` kết hợp kiểm tra chỉ-đọc `swatch.db` (nếu còn); hỏi xác nhận `y/n` riêng cho 5 nhóm dữ liệu (video từng volume, ảnh/snapshot/clip bằng chứng, cơ sở dữ liệu & sao lưu cấu hình, tệp nhật ký, user/group `swatch`) mặc định `N` kèm thống kê số tệp + dung lượng và đề nghị `config backup` trước khi xóa DB; `--yes` chỉ tự đồng ý xóa phần mềm hệ thống, bắt buộc `--purge-videos` / `--purge-media` (hoặc `--purge-all` trong kiểm thử vòng đời) mới xóa video/ảnh.
- **Rationale**:
  - Chấm dứt hoàn toàn tình trạng định nghĩa `swatch.service` ở 3 nơi và gỡ cài đặt ở 2 nơi; cho phép kiểm thử tự động toàn trình `snapshot → install → start → update → rollback → uninstall` ngay trong `cargo test` không cần quyền root nhờ `SWATCH_LIFECYCLE_SANDBOX_DIR`.
- **Alternatives considered**:
  - *Giữ logic cài đặt trong `deploy/install.sh`*: Bị loại vì vi phạm Nguyên tắc VII.c và rất khó kiểm thử hoàn tác giao dịch tự động.

---

## R6. Cứng Hóa Bảo Mật Xác Thực, Cấp Quyền Lưu Trữ & Gỡ Bỏ `"direct-experimental"` (`GA-5`, Nguyên tắc V)

- **Decision**:
  1. **Xóa bỏ `?token=` và `?api_key=` khỏi `src/middlewares/auth_guard.rs`**:
     - Khảo sát thực tế xác nhận **100% Web UI (`web/src/`) dùng cookie `HttpOnly` `swatch_session`** và **100% `swatch-client` dùng HTTP Header (`Authorization: Bearer` / `X-API-Key`)** — không thành phần nào của sản phẩm dùng `?token=`!
     - Để hỗ trợ kịch bản tích hợp bên thứ ba cần mở kết nối WebSocket/luồng phát không gửi được header hay cookie, bổ sung dịch vụ vé ngắn hạn dùng một lần `src/modules/auth/stream_ticket_service.rs` (`POST /api/v1/auth/stream-ticket` trả vé ngẫu nhiên hết hạn sau `30 giây`, chỉ đổi được đúng `1 lần` qua tham số `?ticket=<id>` và tự thu dọn khỏi bộ nhớ). Cập nhật 2 tệp kiểm thử (`tests/live_streaming_mse_test.rs`, `tests/v1_7_core_opt_test.rs`) sang dùng header chuẩn hoặc `?ticket=`.
  2. **Bắt buộc đổi mật khẩu lần đầu (`must_change_password`)**:
     - Khi `users.must_change_password == 1`, API `/api/v1/auth/login` và `/api/v1/auth/me` trả cờ `must_change_password: true`; `auth_guard` chặn mọi API nghiệp vụ khác (trả `403 MustChangePassword`) ngoại trừ `/api/v1/auth/me`, `/api/v1/auth/change-password` và `/api/v1/auth/logout`; bổ sung hộp thoại đổi mật khẩu bắt buộc gọn nhẹ trên Web UI khi cờ này bật.
  3. **Cắt bỏ nâng quyền tự động từ Daemon cho lưu trữ (`storage_grant.rs`)**:
     - Tiến trình daemon tuyệt đối không gọi `sudo -n`; nếu thư mục lưu trữ mới chưa có quyền ghi cho tài khoản `swatch`, API trả `403 Forbidden` kèm trường thông báo và câu lệnh chuẩn `sudo swatch storage grant "<đường-dẫn>"` (Web UI hiển thị hộp hướng dẫn sao chép 1 chạm). Lệnh `sudo swatch storage grant` chạy trực tiếp bởi quản trị viên vẫn đi qua bộ kiểm định chặn tuyệt đối thư mục hệ thống/thư mục gốc người dùng và ghi đường dẫn vào `install-manifest.json`.
  4. **Loại bỏ hoàn toàn `"direct-experimental"` WebRTC**:
     - Thu gọn `whep_str0m_handler.rs` thành bộ chuyển tiếp thuần túy qua cầu nối `go2rtc` (`whep_go2rtc_proxy.rs`, xóa toàn bộ ~500 dòng tạo SDP giả lập / STUN / RTP không mã hóa); khi `go2rtc` chưa bật, `POST /api/v1/streams/{id}/whep` trả lỗi `503 Service Unavailable` rõ ràng.
- **Rationale**:
  - Đóng kín đồng thời 4 lỗ hổng bảo mật (`P9`, `P10`, `P11`, `P16` trong `SWATCH-REVIEW-AND-DIRECTION.md`) mà không phá vỡ tương thích ngược của `swatch-client` hay Web UI.
- **Alternatives considered**:
  - *Giữ `?token=` chỉ cho WebSocket*: Bị loại vì URL nâng cấp WebSocket vẫn bị ghi nguyên văn vào access log của Nginx/Cloudflare/Reverse Proxy (vi phạm Nguyên tắc V).

---

## R7. Hợp Nhất Bộ Hẹn Giờ, Nhịp Tim `sd_notify`, Tự Cứu Kẹt Ghi Hình `3 Phút`, Sao Lưu Tự Động & Tối Ưu Luma (`GA-5`, Nguyên tắc IV & VI)

- **Decision**:
  1. **Hợp nhất bộ hẹn giờ nền & lưu đệm cấu hình**:
     - Bỏ vòng lặp riêng 3 giây `spawn_hardware_profile_ticker`; gộp vào nhịp giám sát thống nhất trong `watchdog_service.rs` (chu kỳ cơ sở `5 giây` với `MissedTickBehavior::Skip`), dùng bản lưu đệm trong bộ nhớ cho các ngưỡng cấu hình (`eco_battery_pct`, `low_battery_pct`, `health_retention_days` — chỉ nạp lại khi bảng `settings` được cập nhật) và luôn đọc `HardwareProfile::cached()` trong `record_system_health_sample`.
  2. **Báo hiệu `sd_notify` (`READY=1` + `WATCHDOG=1`) không cần crate ngoài**:
     - Tạo `src/utils/systemd_notify.rs` gửi gói tin qua `std::os::unix::net::UnixDatagram` tới `NOTIFY_SOCKET`: gửi `READY=1` ngay khi dịch vụ mở xong DB + cổng HTTP; mỗi `15 giây` kiểm tra vòng lặp chính và thực hiện kiểm tra sống nhanh tới `DbBatchWriter` trước khi gửi `WATCHDOG=1` (khớp `WatchdogSec=60`).
  3. **Phát hiện & tự phục hồi kẹt ghi hình âm thầm (`> 3 phút`)**:
     - Thêm trường nguyên tử `last_disk_write_ms: portable_atomic::AtomicI64` vào `RecordingIoShared` (cập nhật mỗi khi `MicroFmp4Writer` mở đoạn ghi, xả cụm GOP hoặc đóng đoạn ghi xuống đĩa — **0 thay đổi đối với thuật toán đóng gói không chuyển mã**). Mỗi `30 giây`, bộ giám sát kiểm tra các camera đang bật ghi liên tục (`always`), nằm trong khung giờ lịch ghi hoạt động và `!safety_paused`: nếu quá `180_000 ms` không có ghi đĩa mới (kèm thời gian ân hạn sau khi vừa khởi động camera và giãn cách chống khởi động lặp), hệ thống tự động khởi động lại worker của riêng camera đó, phát sự kiện cảnh báo `recording_stalled` và phản ánh vào `swatch status` / `swatch doctor`.
  4. **Sao lưu cấu hình tự động xoay vòng & nhân bản ổ rời**:
     - Mở rộng `config_backup_service.rs`: mã hóa các trường nhạy cảm trong bản sao lưu tự động trên đĩa (hoặc đặt quyền tệp chặt `0600` thuộc `swatch:swatch`) lưu tại `<data_dir>/backups/auto-config-<timestamp>.json` (giữ tối đa `7 bản` mới nhất, tự kích hoạt trước mỗi lần cập nhật phần mềm và kiểm tra hằng ngày dựa trên dấu băm thay đổi cấu hình); nếu có volume lưu trữ bổ sung khác phân vùng thư mục dữ liệu và đang gắn sẵn, tự động chép 1 bản dự phòng mới nhất vào `<volume_path>/.swatch_backups/latest-config-backup.json` (ghi nhận vào quy trình dọn dẹp của `swatch uninstall`).
  5. **Cô lập vòng lặp Luma Motion (`< 3 % CPU`)**:
     - Trong `luma_motion_detector.rs`: dùng `MissedTickBehavior::Skip`, áp đặt timeout cứng `2.500 ms` cho mỗi lượt lấy ảnh chụp của từng camera, chạy song song có giới hạn qua `Semaphore(max(1, min(2, cpu_cores)))` để camera mạng treo không bao giờ chặn camera khác, đưa bước giải mã JPEG `16×16` vào `spawn_blocking` để không giữ luồng mạng chính, và dọn sạch bộ theo dõi của camera đã xóa.
- **Rationale**:
  - Giảm số lần đánh thức hệ thống và lượt đọc SQLite nền trên máy 1 core / 1 GB RAM, tự động cứu sống cả lỗi treo tiến trình lẫn lỗi treo bộ mã hóa camera mà không can thiệp vào luồng ghi hình chính.
- **Alternatives considered**:
  - *Truy vấn bảng `recording_segments` mỗi phút để tìm camera kẹt ghi hình*: Bị loại vì tốn truy vấn SQLite lặp không cần thiết trong khi biến nguyên tử `AtomicI64` trên `RecordingIoShared` tốn ~0 CPU và chính xác tới từng lần xả GOP (2–4 giây).
