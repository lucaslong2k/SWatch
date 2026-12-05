---

description: "Task list for SWatch 1.0 GA — Product Readiness (CLI-first, Single-Source Lifecycle & Signed Supply Chain)"
---

# Tasks: SWatch 1.0 GA — Sẵn Sàng Sản Phẩm

**Input**: Design documents from `/specs/010-ga-product-readiness/` (`spec.md`, `plan.md`, `research.md`, `data-model.md`, `contracts/`, `quickstart.md`)

**Prerequisites**: `plan.md` (required), `spec.md` (required — 6 User Stories `GA-1`..`GA-6`), `research.md`, `data-model.md`, `contracts/cli-commands-and-exit-codes.md`, `contracts/lifecycle-and-signed-updater.md`

**Tests**: BAO GỒM ĐẦY ĐỦ — Đặc tả (`GA-2`, `GA-3.5`, `GA-4.2`, `GA-4.6`, `GA-6.4`, `SC-001`..`SC-007`) và Constitution `v1.2.0` (Cổng Phát hành GA) yêu cầu bắt buộc kiểm thử tự động cho CLI chỉ-đọc, vòng đời sandbox `0 artifact sót`, từ chối 100% gói thiếu/sai chữ ký `ed25519`, tự hoàn tác `≤ 60 giây` và số đo hiệu năng trước/sau.

**Organization**: Các tác vụ được tổ chức theo giai đoạn nền tảng và từng User Story (`US1` = `GA-1` .. `US6` = `GA-6`) để mỗi giai đoạn đóng gói thành 1 binary hoàn chỉnh chạy và kiểm thử độc lập được (Nguyên tắc VI).

## Format: `[ID] [P?] [Story] Description`

- **[P]**: Có thể thực thi song song (khác tệp nguồn, không phụ thuộc tác vụ chưa hoàn tất trong cùng pha)
- **[Story]**: Nhãn User Story (`[US1]`..`[US6]` tương ứng `GA-1`..`GA-6`; không gắn trên Setup, Foundational và Polish)
- Mọi tác vụ đều chỉ rõ đường dẫn tệp chính xác và ràng buộc dữ liệu nguyên văn từ `data-model.md` / `contracts/`

---

## Phase 1: Setup & Baseline Measurement (Giai đoạn 0 — Mốc Đo Tham Chiếu & Dọn Bề Mặt Ngoài Phạm Vi)

**Purpose**: Đo số liệu gốc của `v1.7.0` trước khi thay đổi và gỡ bỏ các cây phụ thuộc/tệp TUI + Windows ngoài phạm vi sản phẩm (Nguyên tắc I & VII.a)

- [X] T001 Đo và ghi nhận bộ số liệu baseline của bản `v1.7.0` trên môi trường giới hạn `1 CPU / 1 GB RAM` với 4 luồng camera `1080p` (dung lượng `target/release/swatch`, `VmRSS`, `% CPU`, số lần đánh thức/giây, thời gian dừng tuần tự và khoảng hở ghi hình `p50`/`p95` khi restart) vào `specs/010-ga-product-readiness/baseline-metrics.md`
- [X] T002 Cập nhật `Cargo.toml` để xóa bỏ 3 phụ thuộc TUI (`ratatui`, `crossterm`, `unicode-width`) và khai báo trực tiếp `ring = "0.17"` (tái sử dụng `ring v0.17.14` sẵn có trong `Cargo.lock`, 0 crate mới)
- [X] T003 [P] Xóa hoàn toàn thư mục `src/cli/tui/` (25 tệp), `src/cli/interactive_menu.rs`, `src/cli/windows_tray.rs`, `tests/tui_state_and_render_test.rs`, gỡ khai báo tương ứng trong `src/cli/mod.rs` và xóa helper/test `crossterm` trong `tests/flexible_storage_and_uninstall_test.rs`
- [X] T004 Gỡ bỏ toàn bộ nhánh `#[cfg(windows)]` và logic đường dẫn/FFI Windows trên `src/main.rs`, `src/cli/cli_parser.rs`, `src/cli/cli_runner.rs`, `src/cli/cli_uninstall.rs`, `src/utils/path_validator.rs`, `src/modules/storage/storage_grant.rs`, `src/modules/storage/storage_pool.rs`, `src/modules/hardware/power_supply_monitor.rs`, `src/modules/system/update_binary_swapper.rs`, `src/modules/system/update_manifest.rs`, `tests/flexible_storage_and_uninstall_test.rs` và `tests/phase5_webrtc_mqtt_cli_test.rs`

---

## Phase 2: Foundational (Hạ Tầng Nền Tảng Bắt Buộc Trước Mọi User Story)

**Purpose**: Xây dựng khóa tệp cấp nhân, kết nối SQLite chỉ-đọc, sổ cái `schema_version`, `InstallManifest` trung tâm, bộ xác thực `ed25519` khóa kép, bộ tải luồng ra đĩa và giao thức `sd_notify`

**⚠️ CRITICAL**: Toàn bộ Phase 2 PHẢI hoàn tất và biên dịch sạch trước khi triển khai các User Story

- [X] T005 [P] Tạo bảng hằng số mã thoát chuẩn (`0` `EXIT_OK`, `1` `EXIT_GENERAL_ERROR`, `2` `EXIT_USAGE_ERROR`, `3` `EXIT_SERVICE_UNAVAILABLE`, `4` `EXIT_PERMISSION_DENIED`, `5` `EXIT_CANCELLED_OR_NEEDS_CONFIRM`, `6` `EXIT_LOCK_BUSY`) kèm hàm kiểm tra TTY / `NO_COLOR` chỉ tô màu từ khóa trạng thái tối thiểu tại `src/cli/cli_exit_codes.rs`
- [X] T006 [P] Triển khai khóa tệp cấp nhân Linux bằng `libc::flock` (`LOCK_EX | LOCK_NB`) cho cả khóa tiến trình dịch vụ (`<data_dir>/.swatch.daemon.lock`) lẫn khóa giao dịch vòng đời/ghi ngoại tuyến (`/var/lock/swatch-lifecycle.lock`, tự ánh xạ theo `SWATCH_LIFECYCLE_SANDBOX_DIR`) trong `src/cli/single_instance_guard.rs`
- [X] T007 [P] Tạo tệp di trú cộng thêm `migrations/0003_ga_lifecycle_and_auth.sql` khởi tạo bảng `schema_version (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at_ms INTEGER NOT NULL, checksum_sha256 TEXT NOT NULL)` và thêm 2 cột tương thích ngược `must_change_password INTEGER NOT NULL DEFAULT 0`, `password_locked INTEGER NOT NULL DEFAULT 0` vào bảng `users`
- [X] T008 [P] Triển khai mô-đun `InstallManifest` (`schema_version = 1`, ghi nguyên tử qua `install-manifest.json.tmp` + `sync_all()` + `rename()`, quyền `0640`, hỗ trợ ánh xạ gốc hệ thống qua `SWATCH_LIFECYCLE_SANDBOX_DIR` và tương thích `SWATCH_UNINSTALL_SANDBOX_DIR`, kiểm tra mọi đường dẫn qua `path_validator` chặn tuyệt đối `/`, `/etc`, `/usr`, `/var`, `/home`, `/root` và thư mục gốc tài khoản người dùng) tại `src/cli/install_manifest.rs`
- [X] T009 [P] Triển khai bộ xác thực và ký số `ed25519` khóa kép bằng `ring::signature` (`PRIMARY_RELEASE_PUBKEY_HEX` + `BACKUP_OFFLINE_PUBKEY_HEX` 32 byte, chữ ký hex 128 ký tự = 64 byte, cho phép nạp khóa kiểm thử riêng khi bật cờ môi trường sandbox/test) tại `src/utils/ed25519_verifier.rs`
- [X] T010 [P] Bổ sung hàm tải HTTP luồng trực tiếp xuống đĩa `stream_http_to_file` (đọc từng mảnh `64 KiB`, cập nhật mã băm `Sha256` trên đường bay, kiểm tra trần kích thước `1 MiB ..= 128 MiB` và dung lượng đĩa trống trước khi tải, giữ tăng RSS `< 2 MiB`) trong `src/utils/http_client.rs`
- [X] T011 [P] Triển khai mô-đun giao tiếp `NOTIFY_SOCKET` thuần thư viện chuẩn (`std::os::unix::net::UnixDatagram`) hỗ trợ gửi `READY=1`, `WATCHDOG=1`, `STOPPING=1` và `STATUS=...` tại `src/utils/systemd_notify.rs`
- [X] T012 Triển khai bộ quản lý di trú tuần tự `SchemaMigrator` (tự động ghi nhận lịch sử version `1` & `2` nếu gặp DB cũ trước khi chạy version `3`, kiểm tra `checksum_sha256`) tại `src/db/schema_migrator.rs`, tách `SqlitePool::open_readonly(data_dir)` (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`, không tạo thư mục/DB, không chạy DDL) khỏi `SqlitePool::open` trong `src/db/sqlite_pool.rs`, và khai báo xuất mô-đun tập trung cho toàn bộ tệp mới của Phase 2 tại `src/db/mod.rs`, `src/cli/mod.rs` và `src/utils/mod.rs`

**Checkpoint**: Hạ tầng nền tảng hoàn tất — sẵn sàng triển khai độc lập từng User Story

---

## Phase 3: User Story 1 (GA-1) - Vận Hành 100% Bằng CLI Chuyên Nghiệp, Không Còn TUI (Priority: P1) 🎯 MVP

**Goal**: Cung cấp giao diện vận hành dòng lệnh chuẩn Unix một lệnh một việc, đầy đủ bộ lệnh quản trị + `--json` + `bash`/`zsh` completion + mã thoát `0..=6`, mở SQLite hoàn toàn chỉ-đọc không làm tăng tải dịch vụ ghi hình và không bao giờ treo khi thiếu TTY

**Independent Test**: Gọi `swatch` không đối số thoát ngay mã `0`; chạy mọi lệnh đọc với `--json` trả JSON hợp lệ trên `stdout` và tách log sang `stderr`; kiểm tra `NO_COLOR=1` và pipe không xuất mã ANSI; chạy `swatch status` mỗi giây khi daemon đang ghi hình xác nhận `0` kết nối ghi / `0` DDL migration; chạy lệnh cần xác nhận với `</dev/null` không có `--yes` thoát ngay mã `5`; kiểm tra `logs -f` đọc trực tiếp tệp log; xác nhận `cargo tree` không còn crate TUI và dung lượng binary giảm so với baseline `T001`

### Tests for User Story 1

- [X] T013 [P] [US1] Viết bộ kiểm thử tích hợp cho hợp đồng CLI chỉ-đọc, phân tách `stdout`/`stderr` với `--json`, quy tắc `NO_COLOR`/non-TTY, mã thoát `0..=6`, từ chối không treo mã `5` khi thiếu TTY và `logs -f` tail tệp tại `tests/ga_cli_and_security_hardening_test.rs` (đồng thời cập nhật kỳ vọng menu cũ trong `tests/phase5_webrtc_mqtt_cli_test.rs` và `tests/v1_4_perf_cli_test.rs`)

### Implementation for User Story 1

- [X] T014 [US1] Nâng cấp bộ phân tích tham số tại `src/cli/cli_parser.rs` (và khai báo mô-đun `cli_doctor`, `cli_completion` tại `src/cli/mod.rs`) hỗ trợ trọn bộ cây lệnh chuẩn (`status`, `info`, `version`, `doctor`, `service`, `logs`, `cam ls|scan|probe|add|rm|edit`, `storage ls|add|set-default|grant|check`, `passwd`, `user ls`, `config get|set|backup|restore`, `port`, `update status|check|apply|rollback|schedule`, `install`, `uninstall`, `repair`, `migrate`, `completion bash|zsh`), các cờ chung (`--yes/-y`, `--dry-run`, `--data-dir`, `--quiet/-q`, `--verbose/-v`, `--json`), trả mã thoát `2` khi sai cú pháp, và ánh xạ `swatch`/`sw` không đối số về chế độ in tóm tắt gọn rồi thoát
- [X] T015 [P] [US1] Triển khai lệnh chẩn đoán `swatch doctor [--preflight] [--json]` đánh giá đầy đủ các hạng mục (`root`, kiến trúc CPU, `glibc >= 2.31` & từ chối `musl`, `systemd`, CA certificates, dung lượng đĩa & sàn an toàn, RAM/cgroup, cổng HTTP, UDP `3702`/WHEP, đồng bộ giờ NTP, xung đột cài đặt cũ, công cụ tùy chọn `ffmpeg`/`smartctl`/`go2rtc`, và mục `recording_stall` đọc từ cấu trúc trạng thái tùy chọn mặc định rỗng cho tới khi `T047` nối bộ giám sát trực tiếp) xuất `PASS`/`WARN`/`FAIL` kèm hướng khắc phục và `"schema_version": "1.0"` tại `src/cli/cli_doctor.rs`
- [X] T016 [P] [US1] Triển khai bộ sinh kịch bản gợi ý lệnh tự động cho `bash` và `zsh` (`swatch completion bash|zsh`) từ bảng định nghĩa lệnh tĩnh tại `src/cli/cli_completion.rs`
- [X] T017 [US1] Tái cấu trúc `src/cli/cli_system_ops.rs` để `status`, `info`, `version` và `service status` bắt buộc dùng `SqlitePool::open_readonly` (không gọi `sync_sqlite_ownership_to_dir` trên nhánh đọc), xuất `"schema_version": "1.0"` chuẩn khi có `--json`, và chuyển `logs [-n N] [-f] [--since] [--install] [--update]` sang đọc/theo dõi trực tiếp tệp nhật ký trên đĩa (0 truy vấn SQLite)
- [X] T018 [US1] Tái cấu trúc `src/cli/cli_cam_ops.rs` để các lệnh đọc (`cam ls`, `storage ls`, `storage check`) chỉ dùng API cục bộ của daemon hoặc `SqlitePool::open_readonly`, bổ sung `cam edit` và `storage check`, yêu cầu các lệnh ghi ngoại tuyến khi daemon dừng phải giữ khóa `swatch-lifecycle.lock` và xác nhận `.swatch.daemon.lock` đang rảnh trước khi mở kết nối ghi, đồng thời cập nhật mọi volume lưu trữ mới vào `InstallManifest`
- [X] T019 [US1] Bổ sung thực thi cho `user ls`, `passwd <username> [--stdin]` (xóa cờ `must_change_password` và `password_locked`), `config get|set|backup|restore` (ẩn `master_enc_key` và `jwt_secret` khi gọi `config get`), `migrate`, cổng chặn không treo khi thiếu TTY (trả `EXIT_CANCELLED_OR_NEEDS_CONFIRM = 5`) và định tuyến toàn bộ mã thoát `0..=6` tại `src/cli/cli_runner.rs` và `src/main.rs`
- [X] T020 [US1] Chạy kiểm thử nghiệm thu độc lập cho User Story 1, xác nhận `0` crate TUI trong `cargo tree` và cập nhật dung lượng binary sau khi gỡ TUI/Windows vào `specs/010-ga-product-readiness/baseline-metrics.md`

**Checkpoint**: User Story 1 (`GA-1` — MVP CLI chuyên nghiệp chỉ-đọc) hoàn chỉnh và kiểm thử độc lập xanh 100%

---

## Phase 4: User Story 2 (GA-2) - Cài Đặt Thông Minh, Hoàn Tác Giao Dịch & Nhật Ký Đầy Đủ (Priority: P1)

**Goal**: Đưa toàn bộ logic cài đặt về lệnh `swatch install` duy nhất kiểm thử được trong sandbox, tự chọn cổng khi trùng, tự cài gói tối thiểu bắt buộc, dừng sớm nếu preflight `FAIL`, tự hoàn tác sạch qua `UndoStack` nếu lỗi giữa chừng, ghi nhật ký `/var/log/swatch/install-<thời gian>.log` và bảo vệ tuyệt đối mật khẩu `admin` khởi tạo theo môi trường TTY / non-TTY

**Independent Test**: Giả lập trong `SWATCH_LIFECYCLE_SANDBOX_DIR` từng kịch bản lỗi: cổng mặc định bận, thiếu gói kèm/không kèm `--skip-deps`, môi trường `FAIL` preflight dừng trước khi tạo tệp, chạy lại trên thư mục đã có DB/video giữ nguyên dữ liệu, ép lỗi ở bước giữa xác nhận `UndoStack` trả sạch nguyên trạng, kiểm tra nhật ký qua `swatch logs --install`, xác nhận mật khẩu khởi tạo không bao giờ lọt vào log/`journald` và kiểm tra `--dry-run` không sửa đổi hệ thống

### Tests for User Story 2

- [X] T021 [P] [US2] Tạo tệp kiểm thử vòng đời `tests/ga_lifecycle_sandbox_test.rs` kiểm chứng ma trận cài đặt trong `SWATCH_LIFECYCLE_SANDBOX_DIR`: tự đổi cổng khi cổng mặc định bận, dừng sớm trước khi ghi đĩa khi preflight `FAIL`, `--skip-deps`, chạy lại idempotent bảo toàn dữ liệu, tự hoàn tác `UndoStack` khi lỗi giữa chừng, ghi nhật ký cài đặt đọc lại qua `swatch logs --install`, phân nhánh mật khẩu `admin` TTY (`must_change_password = 1`) vs non-TTY (`password_locked = 1`), và `--dry-run`

### Implementation for User Story 2

- [X] T022 [P] [US2] Cập nhật `deploy/swatch.service` (`User=swatch`, `Group=swatch`, `Type=notify`, `NotifyAccess=main`, `WatchdogSec=60`, `Restart=always`, `RestartSec=1`, `NoNewPrivileges=true`, bỏ `ReadWritePaths=/usr/local/bin`) và tạo mới `deploy/swatch-apply.path` (`PathExists=/var/lib/swatch/staged/apply-trigger.json`) cùng `deploy/swatch-apply.service` (`Type=oneshot`, `User=root`, `ExecStart=/usr/local/bin/swatch update apply-staged --data-dir /var/lib/swatch`) để nhúng trực tiếp qua `include_str!` vào binary
- [X] T023 [US2] Triển khai lệnh nguồn sự thật duy nhất `swatch install` tại `src/cli/cli_install.rs` (giữ khóa `swatch-lifecycle.lock`, chạy `doctor --preflight`, hỗ trợ `--dry-run`, tự cài gói tối thiểu bắt buộc qua `apt`/`dnf`/`yum`/`zypper`/`pacman` ghi vào `InstallManifest` & `SYSTEM_DEPS.md`, tự dò cổng trống `8080` → `8081..=8099` → `18080..=18099`, gỡ `/etc/sudoers.d/swatch-storage` cũ nếu có, đẩy từng bước vào `UndoStack` để hoàn tác ngược khi lỗi, ghi song song màn hình + `/var/log/swatch/install-YYYYmmdd-HHMMSS.log`, lưu `install-manifest.json` và in bảng tổng kết cuối cài đặt) rồi gắn vào `src/cli/cli_runner.rs` và `src/cli/mod.rs`
- [X] T024 [US2] Tái cấu trúc khởi tạo tài khoản `admin` và kiểm soát đăng nhập lần đầu tại `src/config/app_config.rs`, `src/main.rs`, `src/middlewares/auth_guard.rs`, `src/modules/auth/auth_service.rs` và `src/modules/auth/auth_controller.rs`: xóa lệnh `println!` mật khẩu khỏi `swatch start` (daemon), để `swatch install` sinh mật khẩu ngẫu nhiên 16 ký tự in đúng 1 lần kèm `must_change_password = 1` khi có TTY hoặc đặt `password_locked = 1` khi không có TTY, từ chối đăng nhập khi `password_locked == 1`, trả cờ `"must_change_password"` trong `/api/v1/auth/{login,me}` và chặn mọi API ngoài `/api/v1/auth/{me,change-password,logout}` bằng `403 MUST_CHANGE_PASSWORD` cho tới khi đổi mật khẩu thành công
- [X] T025 [P] [US2] Tạo hộp thoại bắt buộc đổi mật khẩu lần đầu `web/src/components/ForcePasswordChangeModal.jsx` (chuẩn 1-1-1, song ngữ `VI/EN`) và kết nối cờ `must_change_password` trong `web/src/state/appStore.js` cùng `web/src/App.jsx`
- [X] T026 [US2] Viết lại `deploy/install.sh` thành kịch bản bootstrap mỏng xác thực kép (~120 dòng: kiểm tra quyền `root`, Linux không phải `musl`/Alpine, kiến trúc `x86_64`/`aarch64`/`armv7l`, `glibc >= 2.31`, `systemd`, cài tối thiểu `curl` + `ca-certificates` nếu thiếu, tải binary + `SHA256SUMS` + `SHA256SUMS.sig` vào `mktemp -d`, kiểm tra `sha256sum` kết hợp xác thực `ed25519` qua `openssl` trên host nếu có sẵn, rồi gọi `exec "$TMP_DIR/swatch" install --verify-bootstrap "$TMP_DIR/SHA256SUMS" "$TMP_DIR/SHA256SUMS.sig" "$@"` để chính binary Rust tự xác thực chữ ký `ed25519` bằng `ring` trước khi ghi bất kỳ tệp hệ thống nào) và kiểm tra cú pháp bằng `bash -n deploy/install.sh`
- [X] T027 [US2] Đồng bộ cơ chế tự chuyển cổng dự phòng lúc khởi động dịch vụ sau cài đặt tại `src/main.rs` và `src/cli/cli_runner.rs` (cập nhật cổng thực tế vào cả `settings.server_port` lẫn `install-manifest.json` khi không bật `--strict-port`, chống crash-loop)

**Checkpoint**: User Story 2 (`GA-2` — Cài đặt thông minh có giao dịch hoàn tác & log đầy đủ) hoàn tất và kiểm thử độc lập xanh 100%

---

## Phase 5: User Story 3 (GA-3) - Gỡ Cài Đặt Sạch, Tích Hợp CLI & Đồng Bộ Bản Kê (Priority: P1)

**Goal**: Xóa bỏ kịch bản gỡ cài đặt rời song song; hợp nhất `swatch uninstall` và `swatch repair` đọc trực tiếp từ `install-manifest.json`, bảo vệ dữ liệu hủy diệt bằng câu hỏi `y/n` riêng mặc định `N` cùng cờ tường minh `--purge-videos` / `--purge-media`, và đảm bảo `0` artifact sót sau khi gỡ toàn bộ

**Independent Test**: Trong `SWATCH_LIFECYCLE_SANDBOX_DIR`, chụp ảnh hệ tệp trước khi cài → `swatch install` → thêm volume phụ + dữ liệu giả lập → kiểm tra gỡ tương tác mặc định `N`, kiểm tra `--yes` giữ nguyên video/ảnh, chạy `swatch repair` khôi phục unit bị xóa, rồi chạy `swatch uninstall --yes --purge-all` xác nhận chênh lệch hệ tệp trước–sau đúng bằng `0`

### Tests for User Story 3

- [X] T028 [P] [US3] Mở rộng `tests/ga_lifecycle_sandbox_test.rs` bổ sung kiểm thử xác nhận `y/n` 5 nhóm dữ liệu (mặc định `N`, hiện số tệp + dung lượng, đề nghị `config backup`), kiểm thử `--yes` chỉ xóa thành phần hệ thống và giữ nguyên video/ảnh/DB/bản sao lưu nếu thiếu cờ tường minh (`--purge-videos`, `--purge-media`, `--purge-db`, `--purge-logs` hoặc `--purge-all`), an toàn khi ổ rời không gắn, lệnh `swatch repair`, đối chiếu vòng đời đầy đủ đạt `0` artifact sót và bài kiểm thử phát hiện lỗi ngay nếu tạo artifact hệ thống không khai báo trong `InstallManifest`

### Implementation for User Story 3

- [X] T029 [P] [US3] Xóa kịch bản gỡ cài đặt song song `deploy/uninstall.sh` và cập nhật các tham chiếu liên quan trong `Makefile`
- [X] T030 [P] [US3] Triển khai lệnh `swatch repair [--dry-run] [--json]` đọc `InstallManifest` để dựng lại 3 đơn vị `systemd`, liên kết `/usr/local/bin/sw`, quyền sở hữu thư mục dữ liệu/nhật ký và nạp lại `systemd` tại `src/cli/cli_repair.rs`, xuất tại `src/cli/mod.rs` và nối vào `src/cli/cli_runner.rs`
- [X] T031 [US3] Nâng cấp `src/cli/cli_uninstall.rs` đọc danh sách tài nguyên từ `InstallManifest` (kết hợp đọc chỉ-đọc `swatch.db` nếu còn), hiển thị dung lượng + số tệp và hỏi `y/n` riêng cho 5 nhóm dữ liệu (video từng volume, ảnh/snapshot/clip bằng chứng, DB & sao lưu cấu hình, tệp nhật ký, user/group `swatch` với mặc định `N`), đề nghị xuất `config backup` trước khi xóa DB, đảm bảo `--yes` mặc định chỉ xóa phần mềm hệ thống và giữ nguyên dữ liệu người dùng cho tới khi truyền cờ tường minh (`--purge-videos`, `--purge-media`, `--purge-db`, `--purge-logs` hoặc `--purge-all`), và cảnh báo an toàn không chạm `/` nếu volume rời bị rút
- [X] T032 [US3] Rà soát và khóa đồng bộ cập nhật `InstallManifest` trên toàn bộ điểm tạo/thay đổi tài nguyên hệ thống (`src/modules/storage/storage_controller.rs`, `src/modules/storage/storage_grant.rs`, `src/cli/cli_cam_ops.rs`, `src/cli/cli_runner.rs` lệnh `port`) và đồng bộ lại các ca kiểm thử trong `tests/flexible_storage_and_uninstall_test.rs`

**Checkpoint**: User Story 3 (`GA-3` — Gỡ cài đặt sạch `0` artifact sót & `repair` đồng bộ manifest) hoàn tất và kiểm thử xanh 100%

---

## Phase 6: User Story 4 (GA-4) - Cập Nhật Tự Động Ký Số `ed25519`, Tự Hoàn Tác & Khoảng Hở Ghi Hình Tối Thiểu (Priority: P1)

**Goal**: Vận hành cập nhật tự động mặc định bật lúc `00:00` và `12:00` giờ địa phương (+ jitter `0–300s`), tải luồng xuống đĩa không tốn RAM, bắt buộc xác thực chữ ký `ed25519` khóa kép + `SHA-256`, áp dụng đặc quyền qua `systemd.path` + `systemd.service` (`root`, `oneshot`) không dùng `sudoers`, sao lưu cấu hình tự động trước nâng cấp, dừng song song các worker camera và tự động rollback về `.prev` trong `≤ 60 giây` nếu hậu kiểm thất bại

**Independent Test**: Dựng máy chủ phát hành giả lập trong bộ test để kiểm chứng: từ chối 100% gói không chữ ký/sai chữ ký dù đúng `SHA-256`, xoay khóa bằng khóa dự phòng ngoại tuyến, tải luồng tăng RSS `< 2 MiB`, lịch địa phương `00:00`/`12:00` kèm thử lại `15 phút`/trần `24 giờ` và chặn `MAJOR`, tự hoàn tác về `.prev` trong `≤ 60s` khi gói mới lỗi khởi động/sức khỏe, rollback binary cũ vẫn mở được DB `version = 3`, và đo khoảng hở ghi hình khi dừng song song 4 camera

### Tests for User Story 4

- [X] T033 [P] [US4] Tạo tệp kiểm thử chuyên sâu `tests/ga_signed_updater_and_rollback_test.rs` (và cập nhật `tests/updater_service_test.rs`) kiểm chứng: lịch địa phương `00:00`/`12:00` khi nhảy giờ/DST + jitter `0..=300s`, từ chối tuyệt đối gói thiếu/sai chữ ký `ed25519`, xác thực bằng cả khóa chính lẫn khóa dự phòng ngoại tuyến, tải luồng giữ RAM phẳng, chặn tự nâng `MAJOR`, `Apply Gate` thử lại `15 phút` / trần `24 giờ`, luồng `apply-staged` tự hoàn tác `.prev` `≤ 60 giây`, tương thích mở DB khi lùi binary 1 phiên bản, và dừng camera song song

### Implementation for User Story 4

- [X] T034 [P] [US4] Nâng cấp `src/modules/system/update_manifest.rs` lên `UpdateManifestV2` (`manifest_schema = 2`, `channel = "stable"`, chỉ giữ đúng 3 khóa `linux-x86_64`, `linux-aarch64`, `linux-armv7`, `size_bytes` trong dải `1 MiB ..= 128 MiB`, `sha256` hex 64 ký tự, `sig_ed25519` & `manifest_sig_ed25519` hex 128 ký tự, chặn hạ cấp `version <= CURRENT_VERSION` khi cập nhật tự động) và thêm lệnh hỗ trợ đóng gói `swatch release-sign` trong `src/cli/cli_parser.rs` & `src/cli/cli_runner.rs`
- [X] T035 [P] [US4] Triển khai bộ lập lịch đồng hồ địa phương `UpdateScheduler` dùng `libc::localtime_r` (`update_policy` thuộc `"auto_apply" | "notify_only" | "disabled"` mặc định `"auto_apply"`, `update_check_times` mảng JSON `1..=4` mốc `HH:MM` mặc định `["00:00","12:00"]`, xuất nhãn múi giờ địa phương, jitter ngẫu nhiên `0..=300s`, chống chạy lặp bằng `update_last_checked_at_ms`, áp dụng ngay ở cả `00:00` lẫn `12:00` khi `Apply Gate` cho phép, và thử lại cục bộ mỗi `15 phút` tới trần `86_400_000 ms` = `24 giờ` khi đang bận) tại `src/modules/system/update_scheduler.rs` và xuất tại `src/modules/system/mod.rs`
- [X] T036 [P] [US4] Mở rộng `src/config/config_backup_service.rs` bổ sung cơ chế sao lưu cấu hình tự động xoay vòng (giữ tối đa `7 bản` mới nhất tại `<data_dir>/backups/auto-config-<ts>.json` với quyền `0600`, chạy tự động trước mỗi lần cập nhật và hằng ngày khi mã băm `auto_backup_last_hash` thay đổi) kèm nhân bản 1 bản dự phòng sang `<volume_path>/.swatch_backups/latest-config-backup.json` trên ổ lưu trữ video bổ sung (và đăng ký dọn dẹp đồng bộ trong `src/cli/cli_uninstall.rs`)
- [X] T037 [US4] Tái cấu trúc `src/modules/system/updater_service.rs` sang quy trình không giữ binary trong RAM và không gọi `sudo -n`: kiểm tra trước dung lượng trống đảm bảo sau khi trừ `2 × size_bytes` vẫn không chạm sàn `OS Disk Safety Floor` (`min_free_percent` / `reserved_free_bytes`), áp dụng giãn cách thử lại tăng dần (`1m → 5m → 15m → 60m`) và tôn trọng header `Retry-After` khi máy chủ phát hành trả `429`/`5xx`, tải luồng xuống `/var/lib/swatch/staged/swatch.staged.part` qua `stream_http_to_file`, xác thực `SHA-256` + chữ ký `ed25519` khóa kép, chạy `self-test` cô lập, kiểm tra `Apply Gate` (chặn `MAJOR` sang `MajorAvailableManualOnly`; hoãn `StagedPendingGate` khi đang ghi sự kiện `events_only` hoặc xuất/tải lên S3), gọi sao lưu cấu hình tự động, ghi nhật ký `/var/log/swatch/update.log` + `update-status.json` và ghi nguyên tử `/var/lib/swatch/staged/apply-trigger.json`
- [X] T038 [US4] Tái cấu trúc `src/modules/system/update_binary_swapper.rs` triển khai lệnh đặc quyền `swatch update apply-staged` và `swatch update rollback`: xóa ngay `apply-trigger.json`, tự tính lại `SHA-256` và xác thực độc lập chữ ký `ed25519` bằng khóa nhúng trong binary đang chạy quyền `root`, chạy `self-test`, sao lưu nguyên tử `/usr/local/bin/swatch -> /usr/local/bin/swatch.prev`, hoán đổi binary mới `0755`, khởi động lại `swatch.service`, chạy vòng `POST-VERIFY` (tối đa `40 giây` đợi dịch vụ `active` + `GET /api/v1/health` `200 OK` tách biệt khỏi lỗi mạng camera lẻ), và tự khôi phục `.prev` + xác nhận sống lại trong tổng ngân sách **`≤ 60 giây`** nếu thất bại
- [X] T039 [US4] Tối ưu quy trình dừng dịch vụ tại `src/main.rs`, `src/modules/cameras/camera_service.rs` và `src/modules/system/system_controller.rs`: gom hợp nhất mọi định danh camera từ `media_hubs`, `sub_media_hubs` và `onvif_event_workers`, dừng đồng thời toàn bộ worker bằng `futures_util::future::join_all` bọc trong giới hạn tổng `5 giây` (0 mở thêm phiên RTSP tới camera)
- [X] T040 [US4] Kết nối nhóm lệnh CLI `swatch update` (`status [--json]`, `check`, `apply [--yes]`, `rollback [--yes]`, `schedule show|set`) tại `src/cli/cli_runner.rs`, đồng bộ API `/api/v1/system/update/*` tại `src/modules/system/system_controller.rs`, và cập nhật giao diện hiển thị/chỉnh lịch `00:00` & `12:00` kèm múi giờ máy chủ cùng thanh cảnh báo bảo mật nổi bật khi gói cập nhật bị từ chối chữ ký (`Rejected`) trong `web/src/pages/OverviewPage.jsx` và `web/src/pages/SettingsPage.jsx` (cùng khóa từ điển `vi.js`/`en.js`)

**Checkpoint**: User Story 4 (`GA-4` — Cập nhật tự động ký số `ed25519`, `systemd.path` root oneshot & rollback `≤ 60s`) hoàn tất và kiểm thử xanh 100%

---

## Phase 7: User Story 5 (GA-5) - Cứng Hóa Độ Tin Cậy, An Ninh Truy Cập & Tối Ưu Máy Yếu Có Số Đo (Priority: P2)

**Goal**: Đóng kín bề mặt lộ token qua URL và nâng quyền lưu trữ tự động, gỡ bỏ nhánh WebRTC thử nghiệm chưa mã hóa, hợp nhất bộ hẹn giờ nền kèm nhịp tim chống treo ngầm `sd_notify` (`60s`), tự phát hiện & khởi động lại camera kẹt ghi hình âm thầm (`> 3 phút`), cô lập vòng lặp Luma Motion (`< 3% CPU`) và chứng minh bằng bảng số đo thực nghiệm trước/sau

**Independent Test**: Xác minh request mang `?token=`/`?api_key=` bị từ chối `401` trong khi cookie `swatch_session`, header `Authorization`/`X-API-Key` và vé dùng 1 lần `?ticket=` (`30s`) hoạt động chuẩn; `/whep` trả `503` khi tắt `go2rtc`; thêm ổ chưa cấp quyền trả `403 STORAGE_PERMISSION_REQUIRED` kèm `grant_command`; giả lập camera ghi liên tục ngừng ghi đĩa `> 3 phút` tự khởi động lại worker và báo trong `doctor`; giả lập 1 camera treo snapshot không làm trễ camera khác; và đo lại đầy đủ `VmRSS`, `% CPU`, số lần đánh thức/giây, khoảng hở ghi hình đối chiếu với `baseline-metrics.md`

### Tests for User Story 5

- [X] T041 [P] [US5] Mở rộng `tests/ga_cli_and_security_hardening_test.rs` bổ sung kiểm thử từ chối `401` với `?token=`/`?api_key=`, cấp & tiêu hủy 1 lần vé `?ticket=` hết hạn sau `30 giây`, trả `503` khi gọi `/whep` lúc `go2rtc` tắt, trả `403 STORAGE_PERMISSION_REQUIRED` kèm `grant_command` (0 gọi `sudo`), rà quét `0` bí mật trong log, nhận gói `READY=1`/`WATCHDOG=1` trên `NOTIFY_SOCKET` giả lập, phát hiện & tự khởi động lại camera kẹt ghi hình `> 180_000 ms`, và cô lập timeout camera chậm trong Luma Motion

### Implementation for User Story 5

- [X] T042 [P] [US5] Triển khai `StreamTicketService` lưu trong bộ nhớ (`ticket_hash: [u8; 32]` băm `SHA-256`, trần tối đa `4.096` vé chờ, giữ `user_id`, `role` thuộc `"admin" | "operator" | "viewer"`, `api_key_id`, `scope_path_prefix`, hạn cứng `expires_at_ms = created_at_ms + 30_000`, tiêu hủy nguyên tử ngay lần đổi đầu tiên) tại `src/modules/auth/stream_ticket_service.rs` và gắn endpoint `POST /api/v1/auth/stream-ticket` vào `src/modules/auth/auth_controller.rs`, `src/modules/auth/mod.rs`, `src/app_state.rs` và `src/lib.rs`
- [X] T043 [US5] Cứng hóa `src/middlewares/auth_guard.rs` để từ chối hoàn toàn `?token=` và `?api_key=` trên query string (`401 Unauthorized`), hỗ trợ xác thực một lần qua `?ticket=` cho các điểm cuối luồng/WebSocket, và cập nhật 2 tệp kiểm thử cũ (`tests/live_streaming_mse_test.rs`, `tests/v1_7_core_opt_test.rs`) sang truyền header `Authorization: Bearer` hoặc vé `?ticket=`
- [X] T044 [P] [US5] Xóa `src/modules/streaming/whep_str0m_handler.rs` (loại bỏ hoàn toàn nhánh `"direct-experimental"` không mã hóa) và tạo mới bộ chuyển tiếp gọn sạch `src/modules/streaming/whep_go2rtc_proxy.rs` (trả `201 Created` qua `go2rtc` khi bật, trả `503 Service Unavailable` rõ ràng khi `go2rtc` tắt), cập nhật `src/modules/streaming/mod.rs`, `src/modules/streaming/stream_controller.rs` và `tests/phase5_webrtc_mqtt_cli_test.rs`
- [X] T045 [P] [US5] Gỡ bỏ hoàn toàn lệnh gọi `sudo -n` tự động khỏi `src/modules/storage/storage_grant.rs` và `src/modules/storage/storage_controller.rs` (khi thư mục mới chưa có quyền ghi thì trả `403 Forbidden` kèm `"code": "STORAGE_PERMISSION_REQUIRED"` và `"grant_command": "sudo swatch storage grant \"<path>\""`), đồng thời cập nhật `web/src/pages/StoragePage.jsx` hiển thị hộp sao chép lệnh cấp quyền rõ ràng cho quản trị viên
- [X] T046 [US5] Bổ sung 2 trường nguyên tử `last_disk_write_ms: portable_atomic::AtomicI64` và `started_at_ms: portable_atomic::AtomicI64` vào `RecordingIoShared` tại `src/modules/storage/recording_io_worker.rs` và cập nhật `last_disk_write_ms` khi mở đoạn ghi, xả cụm GOP hoặc đóng đoạn ghi trong `src/modules/storage/micro_fmp4_writer.rs` (không thay đổi bất kỳ logic đóng gói không chuyển mã nào)
- [X] T047 [US5] Hợp nhất bộ hẹn giờ nền: gỡ `spawn_hardware_profile_ticker` khỏi `src/config/hardware_profile.rs` và `src/lib.rs`, lưu đệm cấu hình ngưỡng giám sát trong bộ nhớ tại `src/config/app_config.rs`, gửi `systemd_notify::notify_ready` sau khi mở DB + cổng mạng tại `src/main.rs`, và nâng cấp `src/modules/hardware/watchdog_service.rs` (chu kỳ cơ sở `5s` `MissedTickBehavior::Skip`: dùng `HardwareProfile::cached()`, gửi `WATCHDOG=1` mỗi `15s` sau khi xác nhận vòng lặp chính + `DbBatchWriter` phản hồi, kiểm tra sao lưu tự động hằng ngày mỗi `60s`, và mỗi `30s` phát hiện camera có `enabled == 1`, `record_mode == "always"`, trong khung `record_schedule_json`, `!safety_paused`, `now_ms - started_at_ms > 180_000` và `now_ms - last_disk_write_ms > 180_000` để tự khởi động lại worker với giãn cách tối thiểu `5 phút`, phát cảnh báo sự cố ghi hình và xuất sang `status`/`doctor`)
- [X] T048 [P] [US5] Tối ưu vòng lặp phát hiện chuyển động ảnh chụp trong `src/modules/ingest/luma_motion_detector.rs`: dùng `MissedTickBehavior::Skip`, áp timeout cứng `2.500 ms` cho mỗi camera, chạy song song có giới hạn qua `Semaphore(max(1, min(2, cpu_cores)))` để camera chậm không chặn camera khác, đưa `decode_jpeg_to_luma_grid_16x16` sang `spawn_blocking` và dọn mục `trackers` của camera đã xóa
- [X] T049 [US5] Rà quét toàn bộ lệnh ghi log trên `src/` đảm bảo `0` mật khẩu/token/API key/khóa bí mật có thể xuất hiện trong tệp log hay `journald`, sau đó chạy đo lại toàn bộ chỉ số sau tối ưu trên môi trường `1 CPU / 1 GB RAM` (đối chiếu trước/sau cho `VmRSS`, `% CPU` gồm xác nhận Luma `< 3% CPU`, số lần đánh thức/giây và khoảng hở ghi hình `p50`/`p95` khi restart) và ghi báo cáo hoàn chỉnh vào `specs/010-ga-product-readiness/baseline-metrics.md`

**Checkpoint**: User Story 5 (`GA-5` — Cứng hóa bảo mật, tự cứu treo/kẹt ngầm & tối ưu máy yếu có số đo) hoàn tất và kiểm thử xanh 100%

---

## Phase 8: User Story 6 (GA-6) - Hồ Sơ Sản Phẩm Hoàn Chỉnh, Pipeline Phát Hành Ký Số & Cổng Nghiệm Thu GA (Priority: P2)

**Goal**: Hoàn thiện đủ 6 tệp hồ sơ gốc trung thực với thực tế sản phẩm, tài liệu vận hành toàn diện kèm bảng tra cứu mã thoát CLI và quy trình phát hành tự động kênh `stable` ký số `ed25519` cho đúng 3 kiến trúc Linux `glibc >= 2.31`

**Independent Test**: Xác nhận đủ 6 tệp gốc tồn tại khác rỗng và khớp 100% hành vi thực tế; kiểm tra cú pháp workflow CI chỉ build đúng 3 target Linux `glibc 2.31`, chạy cổng kiểm thử vòng đời/chữ ký và sinh `SHA256SUMS` + `update-manifest.json` v2 có chữ ký `ed25519` hợp lệ

### Tests for User Story 6

- [X] T050 [P] [US6] Bổ sung bài kiểm thử kiểm tra tính toàn vẹn quy trình ký gói `swatch release-sign` + xác thực `UpdateManifestV2` 3 kiến trúc Linux và sự hiện diện của đủ 6 tệp hồ sơ gốc (`README.md`, `LICENSE`, `SECURITY.md`, `CHANGELOG.md`, `SYSTEM_DEPS.md`, `SWATCH-ROADMAP.md`) trong `tests/ga_signed_updater_and_rollback_test.rs`

### Implementation for User Story 6

- [X] T051 [P] [US6] Tạo mới tệp giấy phép `LICENSE`, chính sách bảo mật `SECURITY.md` (quy trình báo cáo lỗ hổng, mô hình chữ ký số khóa kép `ed25519`, mô hình tách biệt đặc quyền không dùng `sudoers`, phạm vi phiên bản hỗ trợ `1.0.x`) và khởi tạo chuẩn tệp `SYSTEM_DEPS.md` tại thư mục gốc dự án
- [X] T052 [P] [US6] Cập nhật `.github/workflows/release.yml` và `Makefile`: xóa hoàn toàn job `build-windows`, khóa mục tiêu biên dịch ở đúng 3 target Linux `glibc 2.31` (`x86_64-unknown-linux-gnu.2.31`, `aarch64-unknown-linux-gnu.2.31`, `armv7-unknown-linux-gnueabihf.2.31`) trên kênh `stable` theo `SemVer`, tích hợp ký số `ed25519` cho từng gói thực thi và `update-manifest.json` v2 từ kho bí mật môi trường phát hành được bảo vệ, và chạy cổng kiểm thử vòng đời/chữ ký trong CI
- [X] T053 [US6] Đặt phiên bản khởi đầu sạch `version = "1.0.0"` trong `Cargo.toml` & `web/package.json`, viết mới sạch hoàn toàn `CHANGELOG.md` bắt đầu từ mốc `[1.0.0]` (phục vụ kế hoạch đổi tên lưu trữ kho thử nghiệm cũ và tạo kho `SWatch` chính thức mới tinh từ `v1.0.0`, không mang lịch sử thử nghiệm cũ), đồng bộ `SWATCH-ROADMAP.md` và cập nhật toàn diện `README.md` (xóa mọi hướng dẫn TUI/Windows cũ; bổ sung tài liệu cài đặt, `doctor`, lịch cập nhật `00:00`/`12:00`/rollback, sao lưu tự động & khôi phục, gỡ cài đặt an toàn, xử lý sự cố, bảng lệnh CLI + mã thoát `0..=6` và checklist cắt chuyển kho sạch `v1.0.0`)

**Checkpoint**: User Story 6 (`GA-6` — Hồ sơ sản phẩm & quy trình phát hành ký số `1.0 GA`) hoàn tất

---

## Phase 9: Polish, Constitution Check & GA Release Gate

**Purpose**: Đóng gói giao diện Web SPA mới nhất, rà soát cuối cùng quy tắc 1-1-1 / Strict DRY / Zero Dead Code và vượt qua trọn bộ 4 cổng kiểm định **GA Release Gate**

- [X] T054 [P] Đóng gói bản phát hành giao diện Web (`web/package.json` → `npm run build` cập nhật `web/dist/` nhúng vào binary) và rà soát toàn bộ tệp sửa đổi trong `src/` cùng `web/src/` đảm bảo tuân thủ 100% quy tắc 1-1-1, Strict DRY (`utils/`), 0 mã thừa, 0 ghi chú dở dang
- [X] T055 Chạy trọn bộ cổng kiểm định tĩnh và tự động của **GA Release Gate** (`cargo clippy --all-targets -- -D warnings` và `RUSTFLAGS="-D warnings" cargo test --all-targets -- --test-threads=4` trên toàn bộ `tests/`), xác nhận 100% bài kiểm thử cũ và 3 bộ kiểm thử GA mới đều xanh với `0` cảnh báo
- [X] T056 Thực thi kiểm chứng toàn trình theo `specs/010-ga-product-readiness/quickstart.md` (kiểm tra `swatch --data-dir ... </dev/null`, `doctor --json`, vòng đời sandbox `0` artifact sót, khởi chạy thử binary cục bộ kiểm tra giao diện Web không lỗi trang trắng bằng trình duyệt headless cho hộp thoại đổi mật khẩu lần đầu / trang Cài đặt / trang Lưu trữ, sau đó **tắt đúng PID tiến trình thử nghiệm** và xác nhận giải phóng cổng bằng `ps -p <PID>` & `ss -ltnp`)

---

## Dependencies & Execution Order

### Phase Dependencies

- **Phase 1 (Setup & Baseline — `T001`..`T004`)**: Chạy ngay đầu tiên (`T001` bắt buộc chạy trước `T002`..`T004` để chụp số liệu gốc của `v1.7.0` chưa chỉnh sửa).
- **Phase 2 (Foundational — `T005`..`T012`)**: Phụ thuộc Phase 1 hoàn tất — **CHẶN** toàn bộ các User Story cho tới khi khóa `flock`, `open_readonly`, `schema_migrator`, `InstallManifest`, `ed25519_verifier`, `stream_http_to_file` và `systemd_notify` sẵn sàng.
- **Phase 3 → Phase 8 (User Stories `US1`..`US6`)**: Phụ thuộc Phase 2 hoàn tất:
  - **`US1` (`GA-1`, P1 — `T013`..`T020`)**: Không phụ thuộc story khác (cung cấp khung CLI, `doctor` và mã thoát chuẩn).
  - **`US2` (`GA-2`, P1 — `T021`..`T027`)**: Tận dụng `cli_doctor` (`US1`) cho `--preflight` và `InstallManifest` (Phase 2).
  - **`US3` (`GA-3`, P1 — `T028`..`T032`)**: Tận dụng `InstallManifest` (Phase 2) và kiểm thử vòng đời khép kín cùng `swatch install` (`US2`).
  - **`US4` (`GA-4`, P1 — `T033`..`T040`)**: Phụ thuộc Phase 2 (`ed25519_verifier`, `stream_http_to_file`) và đơn vị `swatch-apply.{path,service}` (`T022`); có thể phát triển mô-đun `update_scheduler`, `update_manifest` và `config_backup_service` song song với `US2`/`US3`.
  - **`US5` (`GA-5`, P2 — `T041`..`T049`)**: Có thể triển khai độc lập ngay sau Phase 2 & `US1` (`StreamTicketService`, gỡ `"direct-experimental"`, gỡ `sudo -n` lưu trữ, `sd_notify`, chống kẹt ghi hình `3 phút`, cô lập Luma Motion); riêng bước đo hiệu năng tổng kết `T049` chạy sau khi cả dừng camera song song (`T039`) đã gộp.
  - **`US6` (`GA-6`, P2 — `T050`..`T053`)**: `LICENSE` / `SECURITY.md` (`T051`) và `.github/workflows/release.yml` (`T052`) làm song song được ngay sau `T034` (`swatch release-sign`); tài liệu tổng kết `README.md` / `CHANGELOG.md` (`T053`) chốt sau `US1`..`US5`.
- **Phase 9 (Polish & GA Release Gate — `T054`..`T056`)**: Phụ thuộc toàn bộ `US1`..`US6` hoàn tất.

### Parallel Opportunities

- **Trong Phase 2 (Foundational)**: `T005` (`cli_exit_codes.rs`), `T006` (`single_instance_guard.rs`), `T007` (`0003_ga_lifecycle_and_auth.sql`), `T008` (`install_manifest.rs`), `T009` (`ed25519_verifier.rs`), `T010` (`http_client.rs`) và `T011` (`systemd_notify.rs`) nằm trên 7 tệp hoàn toàn tách biệt (0 chạm chung `mod.rs`) → chạy song song 100%, sau đó `T012` gom khai báo `mod.rs` và `SchemaMigrator`.
- **Trong `US1`**: `T013` (test), `T015` (`cli_doctor.rs`) và `T016` (`cli_completion.rs`) chạy song song.
- **Trong `US2`**: `T021` (test), `T022` (3 đơn vị `deploy/swatch*`) và `T025` (`ForcePasswordChangeModal.jsx`) chạy song song.
- **Trong `US3`**: `T028` (test), `T029` (xóa `deploy/uninstall.sh`) và `T030` (`cli_repair.rs`) chạy song song.
- **Trong `US4`**: `T033` (test), `T034` (`update_manifest.rs`), `T035` (`update_scheduler.rs`) và `T036` (`config_backup_service.rs`) chạy song song.
- **Trong `US5`**: `T041` (test), `T042` (`stream_ticket_service.rs`), `T044` (`whep_go2rtc_proxy.rs`), `T045` (`storage_grant.rs` + `StoragePage.jsx`) và `T048` (`luma_motion_detector.rs`) chạy song song.
- **Trong `US6`**: `T050` (test), `T051` (`LICENSE` + `SECURITY.md` + `SYSTEM_DEPS.md`) và `T052` (`release.yml` + `Makefile`) chạy song song.

---

## Parallel Example: Phase 2 Foundational & User Story 4

```bash
# Ví dụ chạy song song các mô-đun nền tảng độc lập ở Phase 2:
Task: "T005 [P] Tạo bảng hằng số mã thoát chuẩn 0..=6 trong src/cli/cli_exit_codes.rs"
Task: "T008 [P] Triển khai InstallManifest trong src/cli/install_manifest.rs"
Task: "T009 [P] Triển khai bộ xác thực ed25519 khóa kép trong src/utils/ed25519_verifier.rs"
Task: "T010 [P] Bổ sung stream_http_to_file 64 KiB trong src/utils/http_client.rs"
Task: "T011 [P] Triển khai giao tiếp NOTIFY_SOCKET trong src/utils/systemd_notify.rs"

# Ví dụ chạy song song các mô-đun độc lập của User Story 4 (GA-4):
Task: "T033 [P] [US4] Tạo bộ kiểm thử ký số & rollback trong tests/ga_signed_updater_and_rollback_test.rs"
Task: "T034 [P] [US4] Nâng cấp UpdateManifestV2 trong src/modules/system/update_manifest.rs"
Task: "T035 [P] [US4] Triển khai lịch giờ địa phương trong src/modules/system/update_scheduler.rs"
Task: "T036 [P] [US4] Bổ sung sao lưu cấu hình tự động 7 bản trong src/config/config_backup_service.rs"
```

---

## Implementation Strategy

### MVP First (Phase 1 + Phase 2 + User Story 1 / GA-1)

1. Hoàn tất **Phase 1** (`T001`..`T004`): Chụp số liệu baseline `v1.7.0` và gỡ sạch toàn bộ TUI + mã Windows.
2. Hoàn tất **Phase 2** (`T005`..`T012`): Khóa `flock`, `open_readonly`, `schema_version`, `InstallManifest` và hạ tầng mật mã/luồng.
3. Hoàn tất **Phase 3 (`US1` / `GA-1`, `T013`..`T020`)**: Đóng gói binary đầu tiên thuần CLI Unix chỉ-đọc + `swatch doctor` + `completion`.
4. **DỪNG & KIỂM ĐỊNH**: Xác nhận binary biên dịch sạch `0` cảnh báo, giảm kích thước rõ rệt và vượt qua toàn bộ kiểm thử CLI chỉ-đọc trước khi tiến sang `US2`.

### Incremental Delivery (6 Chặng Chuẩn Nguyên Tắc VI)

1. **Chặng 0 (`T001`)**: Báo cáo số liệu baseline thực tế trên `1 CPU / 1 GB RAM`.
2. **Chặng 1 (`T002`..`T020` — `GA-1`)**: Binary thuần CLI chỉ-đọc, `schema_version`, `flock`, `doctor` → `cargo test` xanh.
3. **Chặng 2 (`T021`..`T027` — `GA-2`)**: `swatch install` + `UndoStack` + nhật ký cài đặt + mật khẩu `admin` TTY/non-TTY + bootstrap `install.sh` → kiểm thử sandbox xanh.
4. **Chặng 3 (`T028`..`T032` — `GA-3`)**: `swatch uninstall` + `swatch repair` đồng bộ `InstallManifest` → kiểm thử `0 artifact sót` xanh.
5. **Chặng 4 (`T033`..`T040` — `GA-4`)**: Updater ký số `ed25519` khóa kép + lịch `00:00`/`12:00` giờ địa phương + `swatch-apply.{path,service}` + sao lưu tự động `7 bản` + dừng camera song song + rollback `≤ 60s` → kiểm thử chữ ký/rollback xanh.
6. **Chặng 5 (`T041`..`T056` — `GA-5` + `GA-6` + Gate)**: Cứng hóa xác thực (`?ticket=`, xóa `?token=`, gỡ `"direct-experimental"`, cắt `sudo -n`), `sd_notify` `60s`, chống kẹt ghi hình `3 phút`, cô lập Luma `< 3% CPU`, đo lại số liệu sau tối ưu, hoàn thiện 6 tệp hồ sơ gốc + CI ký số và vượt qua trọn vẹn **GA Release Gate**.

---

## Phase 10: Convergence

- [X] T057 [CRITICAL] Khôi phục cấu hình `[profile.release]` bị khóa cứng (`opt-level = "s"`, `lto = "thin"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`) trong `Cargo.toml` và xác nhận kích thước binary `target/release/swatch` vẫn đạt ngưỡng `<= 9.931.992 B` (`SC-006`) per Constitution I (contradicts)
- [X] T058 [CRITICAL] Khắc phục vi phạm ghi SQLite trực tiếp từ CLI khi daemon đang chạy tại `src/cli/cli_runner.rs` (`swatch port`, `swatch passwd`), `src/cli/cli_config_ops.rs` (`swatch config set`, `swatch config restore`) và `src/cli/cli_local_daemon_client.rs` + `src/middlewares/auth_guard.rs` (cho phép gọi API quản trị nội bộ từ CLI khi `admin.must_change_password == 1`), đảm bảo mọi thao tác ghi khi daemon đang hoạt động đều đi qua API cục bộ của daemon và chỉ mở kết nối ghi trực tiếp khi daemon đã dừng kèm giữ khóa `.swatch.daemon.lock` (`US2/AC7`, `FR-005`) per Constitution VII.b (contradicts)
- [X] T059 [CRITICAL] Đưa bước kiểm tra từ chối query string `?token=` và `?api_key=` lên đầu `AuthUser::from_request_parts` trong `src/middlewares/auth_guard.rs` (kèm kiểm thử hồi quy tại `tests/ga_cli_and_security_hardening_test.rs`) để mọi request mang `?token=` hoặc `?api_key=` trên URL luôn bị trả `401 Unauthorized` kể cả khi trình duyệt/client gửi kèm cookie `swatch_session` hoặc header xác thực (`FR-015`, `US5/AC1`) per Constitution V (contradicts)
- [X] T060 [CRITICAL] Thực hiện đo thực nghiệm có kiểm soát trên cấu hình giới hạn `1 CPU / 1 GB RAM` cho 3 chỉ số bắt buộc còn khuyết trong `specs/010-ga-product-readiness/baseline-metrics.md`: (1) khoảng hở ghi hình `p50`/`p95` khi restart trên 4 luồng RTSP `1080p` kèm xác nhận `0` phiên RTSP phụ (`SC-004`, `p95 <= 10s`), (2) `% CPU` thực tế trước/sau của vòng lặp Luma Motion đạt `< 3% CPU` (`SC-007`, `US5/AC3`), và (3) tải đọc liên tục `swatch status` `1 lần/giây` xác nhận `0` kết nối ghi SQLite và độ lệch CPU/RSS nằm trong nhiễu đo (`SC-005`) per Constitution GA Release Gate #3 (partial)
- [X] T061 [CRITICAL] Đồng bộ trung thực `SWATCH-ROADMAP.md` (`§3.2`, `§5.5`, `§6.1`, `§6.4`, `§8.2`) loại bỏ toàn bộ tham chiếu cũ đã gỡ bỏ (`str0m 0.7`, `whep_str0m_handler.rs`, `deploy/uninstall.sh`, `src/cli/interactive_menu.rs`, ghi chú chưa đo Giai đoạn 0) và cập nhật đúng `whep_go2rtc_proxy.rs`, `deploy/swatch-apply.{path,service}` cùng cây mô-đun `src/cli/*` (`FR-019`, `US6/AC1`) per Constitution GA Release Gate #4 (contradicts)
- [X] T062 [CRITICAL] Tách hàm sao chép clipboard dùng chung sang `web/src/utils/clipboard.js` để tái sử dụng thống nhất tại `web/src/components/StorageGrantBox.jsx` và `web/src/components/ShareLinkModal.jsx`, xóa các dòng comment thừa trong `web/src/utils/wsClient.js` và đóng gói lại `web/dist/` (`T054`) per Constitution VI (partial)
- [X] T063 Sửa thứ tự kiểm tra `ca_certificates` và cờ `--skip-deps` trong `src/cli/cli_install.rs` cùng `deploy/install.sh`: cho phép tự cài `ca-certificates` trước khi chốt hậu kiểm preflight khi không truyền `--skip-deps`, in hướng dẫn cài gói thủ công rõ ràng khi truyền `--skip-deps` mà thiếu phụ thuộc (`US2/AC2`), và tôn trọng cờ `--skip-deps` ngay trong `deploy/install.sh` per FR-008 (contradicts)
- [X] T064 Chuẩn hóa `src/cli/cli_doctor_checks.rs` và `src/cli/cli_doctor.rs`: công nhận `"arm"` (`armv7` 32-bit) là kiến trúc Linux được hỗ trợ chính thức, trả `FAIL` thay vì `WARN` khi chạy `--preflight` trên kiến trúc/hệ điều hành/`glibc` không hỗ trợ (`US2/AC3`), bổ sung kiểm tra dải cổng UDP media `webrtc_udp_port_range`, và chuẩn hóa trạng thái kiểm tra về đúng tập `PASS` / `WARN` / `FAIL` per FR-007 (partial)
- [X] T065 Mở rộng `swatch config restore <FILE>` tại `src/cli/cli_config_ops.rs` để khôi phục được cả tệp sao lưu JSON `ConfigBackupEnvelope` (do sao lưu tự động `auto-config-*.json` / `latest-config-backup.json` và Web UI sinh ra) lẫn tệp ảnh chụp SQLite `.db`, đồng thời bỏ qua sao chép gương lên volume mặc định nằm bên trong `data_dir` tại `src/config/auto_config_backup.rs` per FR-017 (partial)
- [X] T066 Cập nhật dấu thời gian kiểm tra hằng ngày trong `src/config/auto_config_backup.rs` ngay cả khi mã băm cấu hình không đổi (`DailyIfChanged`) để tránh băm lại toàn bộ DB mỗi chu kỳ khi nhàn rỗi, và gỡ lệnh gọi sao lưu tự động bị lặp tại `src/modules/system/updater_service.rs` để chỉ duy trì một bộ điều phối định kỳ duy nhất trong `src/modules/hardware/watchdog_service.rs` per FR-018 (partial)
- [X] T067 Cập nhật `src/modules/hardware/recording_stall_monitor.rs` tra cứu đúng `state.sub_media_hubs` cho các camera cấu hình `record_stream = "sub"` (thay vì chỉ kiểm tra `state.media_hubs`) và bổ sung kiểm thử tự phục hồi kẹt ghi hình `> 3 phút` trên luồng `sub` per FR-018 (partial)
- [X] T068 Khôi phục trạng thái `StagedPendingGate` và `staged_target_version` từ `update-status.json` + gói `staged/swatch.staged` đã xác thực chữ ký khi khởi động daemon trong `src/modules/system/updater_service.rs` để vòng lặp thử lại mỗi `15 phút` không bị rơi mất bản cập nhật đang hoãn sau khi daemon khởi động lại per FR-014 (partial)
- [X] T069 Chiếm khóa vòng đời `/var/lock/swatch-lifecycle.lock` trước khi tạo tệp nhật ký `/var/log/swatch/install-*.log` trong `src/cli/cli_install.rs`, và bổ sung đồng bộ quyền sở hữu cho các thư mục `storage_volumes` đã đăng ký trong `InstallManifest` khi chạy `swatch repair` tại `src/cli/cli_repair.rs` per FR-010 (partial)

---

## Phase 11: Convergence

- [X] T070 [CRITICAL] Thay `acquire_lifecycle_guard` + `SqlitePool::open` trực tiếp trong `run_update_command_with_options` tại `src/cli/cli_runner.rs` bằng `open_offline_write_session(data_dir)` và kiểm tra `!is_daemon_lock_held(&data_dir)` trước `initialize_database` tại `src/cli/cli_install.rs` (kèm kiểm thử hồi quy mã thoát `EXIT_LOCK_BUSY = 6` trong `tests/ga_cli_and_security_hardening_test.rs`) để đóng kín điểm cuối cùng CLI có thể mở kết nối ghi/migration khi daemon đang giữ khóa `.swatch.daemon.lock` per Constitution VII.b (contradicts)
- [X] T071 Đo thực nghiệm tốc độ đánh thức hệ thống ở trạng thái ổn định (`voluntary_ctxt_switches/s` trên `/proc/<pid>/task/*/status`) trên cấu hình giới hạn `1 CPU / 1 GB RAM` (khi nhàn rỗi `0` camera và khi ghi ổn định `4×1080p`, đối chiếu trước/sau gộp bộ hẹn giờ nền với `v1.7.0`) và bổ sung đầy đủ vào bảng số liệu tại `specs/010-ga-product-readiness/baseline-metrics.md` per SC-007 (partial)
- [X] T072 Đồng bộ chính xác `README.md` (`§3` và `§5`): sửa mô tả trạng thái công cụ tùy chọn của `swatch doctor` từ `INFO`/`WARN` thành `PASS`/`WARN` (khớp tập trạng thái chuẩn `PASS` / `WARN` / `FAIL` của `FR-007`), và bổ sung ví dụ khôi phục trực tiếp tệp sao lưu tự động JSON (`auto-config-*.json` / `latest-config-backup.json`) bằng `swatch config restore` (`FR-017`) per US6/AC1 (contradicts)
