# Implementation Plan: SWatch 1.0 GA — Sẵn Sàng Sản Phẩm (Vận Hành CLI-first, Vòng Đời Một Nguồn Sự Thật & An Toàn Chuỗi Cung Ứng)

**Branch**: `feat/ga-product-readiness` | **Date**: 2026-12-05 | **Spec**: [spec.md](./spec.md)

**Input**: Feature specification from `specs/010-ga-product-readiness/spec.md`

## Summary

Đưa **SWatch** từ trạng thái thử nghiệm (`v1.7.0`) lên chất lượng sản phẩm chính thức (**`1.0 GA`**) cho mục tiêu máy chủ yếu (`1 core / 1 GB RAM`, 3 kiến trúc Linux `glibc >= 2.31` có `systemd`), giữ nguyên tuyệt đối **100% lõi ghi hình không chuyển mã (zero-transcode) 24/7** và nâng cấp toàn diện tầng vận hành – vòng đời – bảo mật chuỗi cung ứng theo 6 trụ cột:

1. **Vận hành 100% CLI chuẩn Unix & Tinh gọn Đóng gói (`GA-1`)**: Xóa hoàn toàn TUI (`src/cli/tui/**`, `interactive_menu.rs`, 3 crate `ratatui`, `crossterm`, `unicode-width`) và toàn bộ mã/job build Windows ngoài phạm vi; chuẩn hóa CLI thuần văn bản có `--json` ổn định, bảng mã thoát `0..=6`, sinh `bash`/`zsh` completion, không bao giờ treo khi thiếu TTY, mở SQLite **chỉ-đọc (`SQLITE_OPEN_READ_ONLY`)** từ CLI kết hợp khóa độc quyền cấp nhân `libc::flock`.
2. **Trình Cài đặt Một Nguồn Sự thật, Giao dịch Hoàn tác & Nhật ký Đầy đủ (`GA-2`)**: Thu gọn `deploy/install.sh` thành kịch bản bootstrap mỏng chuyển quyền cho `swatch install` (nhúng sẵn các đơn vị `systemd`); tích hợp `swatch doctor --preflight`, tự chọn cổng dự phòng, tự cài gói tối thiểu bắt buộc (ghi `SYSTEM_DEPS.md` + manifest), hoàn tác sạch qua `UndoStack` nếu lỗi giữa chừng, ghi nhật ký đồng thời ra `/var/log/swatch/install-<thời gian>.log` (`swatch logs --install`), và khởi tạo mật khẩu `admin` an toàn theo môi trường TTY (`must_change_password` khi có TTY; `password_locked` khi cài tự động không TTY) không bao giờ lộ vào `journald`.
3. **Gỡ Cài đặt & Sửa chữa Đồng bộ theo `install-manifest.json` (`GA-3`)**: Xóa `deploy/uninstall.sh`; duy trì `/var/lib/swatch/install-manifest.json` theo dõi 100% thành phần hệ thống và ổ lưu trữ bổ sung; `swatch uninstall` hỏi xác nhận `y/n` riêng từng nhóm dữ liệu quan trọng (mặc định `N`, hiện số tệp + dung lượng, đề nghị `config backup`), yêu cầu cờ tường minh `--purge-videos` / `--purge-media` khi xóa dữ liệu ở chế độ tự động, và vượt qua kiểm thử vòng đời cô lập `SWATCH_LIFECYCLE_SANDBOX_DIR` với **`0` artifact sót**.
4. **Cập nhật Tự động Ký số `ed25519` Khóa Kép & Tách Biệt Đặc Quyền (`GA-4`)**: Tận dụng crate `ring v0.17` sẵn có trong cây biên dịch (0 byte phụ thuộc mới) để xác thực bắt buộc `SHA-256` + chữ ký `ed25519` đối chiếu **2 khóa công khai nhúng cứng** (khóa phát hành tự động + khóa dự phòng ngoại tuyến xoay khóa); lập lịch theo đồng hồ địa phương `["00:00", "12:00"]` (`libc::localtime_r`) kèm jitter `0–300s`, áp dụng ngay khi `Apply Gate` cho phép (nếu bận thì kiểm tra lại cục bộ mỗi `15 phút`, trần `24 giờ`, chặn tự nâng `MAJOR`); tải luồng 64 KiB trực tiếp xuống đĩa; áp dụng đặc quyền qua `swatch-apply.path` + `swatch-apply.service` (`root`, `oneshot`) tự xác thực lại chữ ký (cho phép bật `NoNewPrivileges=true` trên daemon và xóa hẳn `sudoers`); tự hoàn tác về `.prev` trong **`≤ 60 giây`** nếu hậu kiểm thất bại; dừng song song toàn bộ worker camera (`join_all` + `RestartSec=1`) để giữ khoảng hở ghi hình trong ngân sách `p95 ≤ 10s` (mục tiêu mở rộng `≤ 6s`).
5. **Cứng hóa Bảo mật, Tối ưu Máy Yếu Có Số đo & Tự Cứu Sự cố Ngầm (`GA-5`)**: Bổ sung bảng `schema_version` tương thích ngược 1 phiên bản + sao lưu cấu hình tự động xoay vòng `7 bản` (nhân bản sang ổ lưu trữ video rời nếu có); gộp bộ hẹn giờ nền + báo hiệu sẵn sàng/nhịp tim `sd_notify` (`WatchdogSec=60`) qua `UnixDatagram` thuần chuẩn; phát hiện và tự khởi động lại camera bị **kẹt ghi hình âm thầm quá `3 phút`** (`RecordingIoShared.last_disk_write_ms`); cô lập timeout & song song giới hạn cho vòng lặp Luma (`< 3% CPU`); xóa bỏ `?token=`/`?api_key=` trên URL (thay bằng vé một lần `30s` `/api/v1/auth/stream-ticket`), cắt bỏ nâng quyền lưu trữ tự động từ daemon và gỡ bỏ hoàn toàn nhánh `"direct-experimental"` WebRTC.
6. **Hồ sơ Sản phẩm & Cổng Phát hành Ký số `1.0 GA` (`GA-6`)**: Hoàn thiện đủ 6 tệp gốc (`README.md`, `LICENSE`, `SECURITY.md`, `CHANGELOG.md`, `SYSTEM_DEPS.md`, `SWATCH-ROADMAP.md`), tài liệu vận hành + bảng mã thoát, pipeline phát hành kênh `stable` ký số `ed25519` cho đúng 3 target Linux `glibc >= 2.31` và cổng kiểm định tự động **GA Release Gate**.

## Technical Context

**Language/Version**: Rust 2024 Edition (`rustc 1.85+`) + Embedded Frontend SPA (Preact 10.25 + `@preact/signals` 2.0 + Tailwind CSS v4 + Vite 6, ES Module `"type": "module"`)

**Primary Dependencies**: Giữ nguyên bộ crate lõi hiện hữu (`tokio`, `axum 0.8`, `rusqlite 0.32` bundled, `retina 0.4`, `rustls 0.23` + `hyper-rustls 0.27`, `mimalloc` trên Linux 64-bit, `portable-atomic`, `libc`, `sha2`, `aes-gcm`, `argon2`, `zune-jpeg`); khai báo trực tiếp `ring = "0.17"` (đã có sẵn `ring v0.17.14` trong `Cargo.lock`, 0 phụ thuộc mới); **XÓA BỎ** `ratatui`, `crossterm`, `unicode-width`

**Storage**: 1 tệp SQLite WAL duy nhất (`swatch.db`) qua `DbBatchWriter` + Multi-Reader Pool + `SqlitePool::open_readonly` cho CLI + sổ cái `schema_version`; Micro-fMP4 rolling segments trên các `storage_volumes`; hồ sơ vòng đời `/var/lib/swatch/install-manifest.json` và bản sao lưu cấu hình tự động xoay vòng

**Testing**: `cargo clippy --all-targets -- -D warnings`, `RUSTFLAGS="-D warnings" cargo test --all-targets -- --test-threads=4`, kiểm thử vòng đời cô lập qua `SWATCH_LIFECYCLE_SANDBOX_DIR`, kiểm thử chữ ký `ed25519` & tự hoàn tác `≤ 60s`, kiểm thử hiệu năng trước/sau và build Web SPA (`npm run build`)

**Target Platform**: Chỉ 3 kiến trúc Linux `glibc >= 2.31` có `systemd` qua `cargo-zigbuild`: `x86_64-unknown-linux-gnu.2.31`, `aarch64-unknown-linux-gnu.2.31`, `armv7-unknown-linux-gnueabihf.2.31` (Windows/macOS/`musl` ngoài phạm vi)

**Project Type**: Single standalone Linux NVR/VMS daemon & Unix CLI binary with embedded Web SPA

**Performance Goals**: Cài đặt mới `≤ 3 phút` (ngoài thời gian mạng); tự động rollback cập nhật lỗi `≤ 60 giây`; khoảng hở ghi hình khi restart `p95 ≤ 10 giây/camera` trên `1 core / 1 GB RAM` với 4 camera `1080p` (mục tiêu mở rộng `≤ 6 giây`, hiệu chỉnh từ số đo GĐ 0); phát hiện chuyển động Luma `< 3% CPU`; tải gói cập nhật tăng RSS `< 2 MiB`; `swatch status` 1 lần/giây suốt 10 phút không tạo kết nối ghi và không làm tăng CPU/RAM daemon; kích thước binary phát hành nhỏ hơn bản `v1.7.0`

**Constraints**: Tuân thủ tuyệt đối 7 Nguyên tắc Cốt lõi của Constitution `v1.2.0`; **0 thay đổi đối với thuật toán lõi ghi hình zero-transcode**; tương thích ngược 100% API `/api/v1/*` với `swatch-client` và Web UI; Quy tắc 1-1-1 (1 Tính năng = 1 Struct/Component = 1 File) & Strict DRY (`utils/`) cho toàn bộ mô-đun mới/sửa đổi; Zero Shell Injection; `0` cảnh báo biên dịch

**Scale/Scope**: Xóa ~6.400 dòng mã TUI/Windows/Experimental WHEP + 1 kịch bản shell rời; tạo mới ~12 mô-đun 1-1-1 gọn sạch cho CLI/Lifecycle/Signed Updater/Security/Systemd Notify + 3 bộ kiểm thử tích hợp GA + hoàn thiện 6 tệp tài liệu gốc; thực thi theo 6 chặng tuần tự (`GĐ 0` → `GĐ 5`), mỗi chặng ra 1 binary chạy độc lập

## Constitution Check

*GATE: Đánh giá trước Phase 0 và tái xác nhận sau thiết kế Phase 1 đối chiếu `.specify/memory/constitution.md` (`v1.2.0`) — **ALL 7 PRINCIPLES PASS (0 VIOLATIONS)**.*

| Principle | Compliance Check |
|-----------|------------------|
| I. Kiến trúc Tối ưu Tự nhiên, Zero-Transcode & Không Đánh đổi UX | **PASS**: Giữ nguyên 1 binary Rust duy nhất (`mimalloc`, `rust-embed` Preact SPA) và 100% Zero-Transcode trong Core; Web UI chỉ bổ sung hộp thoại đổi mật khẩu lần đầu & hiển thị lệnh cấp quyền ổ đĩa mượt mà; loại bỏ hoàn toàn mã/job Windows để khóa cứng đúng 3 target Linux `glibc 2.31+`. |
| II. Power-Loss-Safe Micro-fMP4, Rào chắn Codec & SQLite WAL (`DbBatchWriter`) | **PASS**: Lõi ghi Micro-fMP4, `StartupCrashRecovery` và rào chắn G.711/H.265 giữ nguyên 100%; bổ sung bảng `schema_version` (`src/db/schema_migrator.rs`) chỉ cộng thêm và tương thích ngược 1 phiên bản, chạy độc quyền tại daemon/`install`/`migrate`. |
| III. Single-Ingest 1-ra-N, Pre-Record GOP & Async Streaming I/O | **PASS**: Quá trình cập nhật không chạy song song 2 daemon nên mở `0` phiên RTSP phụ tới camera; tải gói cập nhật stream trực tiếp từng mảnh 64 KiB xuống đĩa (`stream_http_to_file`), tuyệt đối không giữ trọn binary trong RAM. |
| IV. Ranh giới Lai 80/20 & Cách ly Tuyệt đối Plugin Ngoài | **PASS**: Không thêm bất kỳ thư viện C++/AI hay `.so` nào (tận dụng `ring` sẵn có và `UnixDatagram` chuẩn); cô lập timeout `2.5s` + `spawn_blocking` cho Luma Motion kèm đo thực nghiệm xác nhận `< 3% CPU`; gỡ bỏ nhánh `"direct-experimental"` chưa hoàn thiện, giữ cầu nối `go2rtc` chuẩn. |
| V. Bảo vệ Phần cứng Cũ, OS Disk Safety Floor & Bảo mật Hạ tầng | **PASS**: Bắt buộc xác thực `ed25519` khóa kép + `SHA-256`; xóa hẳn `/etc/sudoers.d/swatch-storage` (0 wildcard sudoers) và bật `NoNewPrivileges=true` cho daemon; xóa `?token=`/`?api_key=` trên URL (thay bằng vé một lần `30s`); không bao giờ in mật khẩu/bí mật vào log hay `journald`. |
| VI. Quy tắc 1-1-1, Strict DRY (`utils/`) & Nghiệm thu Incremental | **PASS**: Toàn bộ mô-đun mới (`ed25519_verifier`, `systemd_notify`, `schema_migrator`, `install_manifest`, `cli_install`, `cli_repair`, `cli_doctor`, `cli_completion`, `update_scheduler`, `stream_ticket_service`, `whep_go2rtc_proxy`) tách 1-1-1 rạch ròi; triển khai thành 6 chặng incremental (`GĐ 0` → `GĐ 5`) kèm số đo trước/sau thực tế. |
| VII. Vận hành CLI-first & Vòng đời Cài đặt – Cập nhật – Gỡ cài đặt | **PASS**: Gỡ sạch TUI & crate TUI; CLI chuẩn Unix có `--json`, mã thoát `0..=6`, không treo khi thiếu TTY, mở SQLite `SQLITE_OPEN_READ_ONLY` + khóa `flock`; `install.sh` mỏng gọi `swatch install`; `install`/`uninstall`/`repair` đồng bộ 100% qua `install-manifest.json` với kiểm thử sandbox `0` artifact sót; cập nhật qua `systemd.path` + `systemd.service` (`root`, `oneshot`) tự xác thực chữ ký, dừng camera song song và tự rollback `≤ 60s`. |

## Project Structure

### Documentation (this feature)

```text
specs/010-ga-product-readiness/
├── spec.md                                    # Đặc tả sản phẩm đã làm rõ (16/16 checklist PASS)
├── plan.md                                    # Kế hoạch triển khai kỹ thuật (tệp này)
├── research.md                                # Kết quả khảo sát mã nguồn & quyết định Phase 0
├── data-model.md                              # Lược đồ schema_version, InstallManifest, SignedManifest, Ticket
├── quickstart.md                              # Hướng dẫn đo baseline, kiểm thử sandbox & GA Release Gate
├── checklists/
│   └── requirements.md                        # Checklist chất lượng đặc tả (16/16 PASS)
└── contracts/
    ├── cli-commands-and-exit-codes.md         # Hợp đồng cây lệnh CLI, cờ chung, JSON schema & mã thoát 0..=6
    └── lifecycle-and-signed-updater.md        # Hợp đồng install/uninstall, systemd root updater & HTTP/WS auth
```

### Source Code (repository root)

```text
# Các tệp XÓA BỎ hoàn toàn trong đợt nâng cấp 1.0 GA:
# - src/cli/tui/**                             (25 tệp giao diện TUI toàn màn hình)
# - src/cli/interactive_menu.rs                (menu chọn số tương tác)
# - src/cli/windows_tray.rs                    (khay hệ thống Windows ngoài phạm vi)
# - src/modules/streaming/whep_str0m_handler.rs (thay bằng whep_go2rtc_proxy.rs gọn sạch)
# - deploy/uninstall.sh                        (xóa kịch bản gỡ cài đặt rời song song)
# - tests/tui_state_and_render_test.rs         (xóa kiểm thử TUI cũ)

migrations/
├── 0001_initial_schema.sql                    # Giữ nguyên
├── 0002_camera_onvif_events_toggle.sql        # Giữ nguyên
└── 0003_ga_lifecycle_and_auth.sql             # [NEW] Bảng schema_version + users.{must_change_password,password_locked}

src/
├── main.rs                                    # [MOD] Bỏ Windows/in mật khẩu stdout; dừng camera song song; gửi sd_notify READY=1; mã thoát chuẩn
├── lib.rs                                     # [MOD] Gắn route /api/v1/auth/stream-ticket; bỏ spawn_hardware_profile_ticker rời
├── utils/
│   ├── ed25519_verifier.rs                    # [NEW] Xác thực & ký số ed25519 khóa kép qua ring (1-1-1, DRY)
│   ├── systemd_notify.rs                      # [NEW] Gửi READY=1 / WATCHDOG=1 / STATUS qua UnixDatagram thuần std
│   ├── http_client.rs                         # [MOD] Bổ sung stream_http_to_file tải luồng 64 KiB + băm SHA-256 trên đường bay
│   └── path_validator.rs                      # [MOD] Gỡ nhánh Windows, giữ chặt rào chắn đường dẫn Linux/sandbox
├── db/
│   ├── sqlite_pool.rs                         # [MOD] Tách open_readonly(data_dir) thuần chỉ-đọc khỏi open() của daemon
│   └── schema_migrator.rs                     # [NEW] Quản lý sổ cái schema_version tuần tự, idempotent & tương thích rollback
├── config/
│   ├── app_config.rs                          # [MOD] Tách khởi tạo mật khẩu admin sang cli_install; lưu đệm cấu hình watchdog
│   ├── config_backup_service.rs               # [MOD] Bổ sung sao lưu tự động xoay vòng 7 bản + nhân bản sang ổ lưu trữ phụ
│   └── hardware_profile.rs                    # [MOD] Gỡ ticker 3s riêng, phục vụ làm mới từ nhịp giám sát hợp nhất
├── cli/
│   ├── cli_exit_codes.rs                      # [NEW] Định nghĩa hằng số & ánh xạ lỗi chuẩn sang mã thoát 0..=6
│   ├── cli_parser.rs                          # [MOD] Mở rộng đầy đủ bộ lệnh GA, cờ chung, tắt màu NO_COLOR/non-TTY
│   ├── cli_runner.rs                          # [MOD] Điều phối CLI chỉ-đọc, kiểm tra non-TTY không treo, tích hợp lệnh mới
│   ├── single_instance_guard.rs               # [MOD] Khóa tệp libc::flock (.swatch.daemon.lock & swatch-lifecycle.lock)
│   ├── install_manifest.rs                    # [NEW] Đọc/ghi nguyên tử install-manifest.json & hỗ trợ SWATCH_LIFECYCLE_SANDBOX_DIR
│   ├── cli_doctor.rs                          # [NEW] Thực thi swatch doctor [--preflight] [--json]
│   ├── cli_install.rs                         # [NEW] Thực thi swatch install (UndoStack, cài gói tối thiểu, log cài đặt, admin TTY/non-TTY)
│   ├── cli_repair.rs                          # [NEW] Thực thi swatch repair khôi phục unit/symlink/quyền từ manifest
│   ├── cli_uninstall.rs                       # [MOD] Đọc install-manifest.json, hỏi y/n 5 nhóm dữ liệu, --purge-videos/--purge-media
│   ├── cli_completion.rs                      # [NEW] Sinh script gợi ý lệnh bash/zsh từ bảng lệnh tĩnh
│   ├── cli_system_ops.rs                      # [MOD] Dùng open_readonly; logs -f tail trực tiếp tệp nhật ký (--install, --update)
│   └── cli_cam_ops.rs                         # [MOD] Dùng open_readonly cho lệnh đọc; đồng bộ storage volume vào install-manifest.json
├── middlewares/
│   └── auth_guard.rs                          # [MOD] Xóa ?token= / ?api_key=; hỗ trợ ?ticket= dùng 1 lần & chặn khi must_change_password=1
└── modules/
    ├── auth/
    │   └── stream_ticket_service.rs           # [NEW] Cấp & tiêu hủy nguyên tử vé truy cập luồng ngắn hạn 30 giây
    ├── streaming/
    │   └── whep_go2rtc_proxy.rs               # [NEW] Chuyển tiếp WHEP thuần qua cầu nối go2rtc (thay whep_str0m_handler.rs)
    ├── storage/
    │   ├── recording_io_worker.rs             # [MOD] Thêm last_disk_write_ms & started_at_ms nguyên tử trên RecordingIoShared
    │   ├── micro_fmp4_writer.rs               # [MOD] Cập nhật mốc last_disk_write_ms khi xả GOP/segment (0 sửa logic muxing)
    │   └── storage_grant.rs                   # [MOD] Bỏ sudo -n tự động từ daemon; trả grant_command tường minh cho Web UI
    ├── ingest/
    │   └── luma_motion_detector.rs            # [MOD] Cô lập timeout 2.5s/cam, Semaphore giới hạn, spawn_blocking decode JPEG
    ├── hardware/
    │   └── watchdog_service.rs                # [MOD] Gộp hẹn giờ 5s, gửi WATCHDOG=1, phát hiện & tự cứu kẹt ghi hình > 3 phút
    └── system/
        ├── update_manifest.rs                 # [MOD] Schema v2 kèm chữ ký ed25519 & chỉ giữ 3 target Linux
        ├── update_scheduler.rs                # [NEW] Lịch 00:00/12:00 giờ địa phương (localtime_r) + jitter 0..300s + thử lại 15p/trần 24h
        ├── update_binary_swapper.rs           # [MOD] Xử lý apply-staged chạy root, tự xác thực ed25519, POST-VERIFY & rollback <= 60s
        └── updater_service.rs                 # [MOD] Tải luồng xuống đĩa, kiểm tra Apply Gate, sao lưu tự động & ghi apply-trigger.json

deploy/
├── install.sh                                 # [MOD] Thu gọn thành bootstrap mỏng (~120 dòng) tải & xác thực rồi exec swatch install
├── swatch.service                             # [MOD] Type=notify, WatchdogSec=60, RestartSec=1, NoNewPrivileges=true (đồng bộ nhúng Rust)
├── swatch-apply.path                          # [NEW] Theo dõi /var/lib/swatch/staged/apply-trigger.json
└── swatch-apply.service                       # [NEW] Oneshot chạy root gọi swatch update apply-staged

web/src/
├── components/
│   └── ForcePasswordChangeModal.jsx           # [NEW] Hộp thoại bắt buộc đổi mật khẩu ở lần đăng nhập đầu tiên (1-1-1)
├── pages/
│   ├── OverviewPage.jsx                       # [MOD] Hiển thị banner cảnh báo bảo mật nổi bật khi gói cập nhật bị từ chối chữ ký
│   ├── StoragePage.jsx                        # [MOD] Hiển thị hướng dẫn sao chép lệnh sudo swatch storage grant khi thiếu quyền
│   └── SettingsPage.jsx                       # [MOD] Hiển thị & chỉnh lịch kiểm tra 00:00/12:00 theo múi giờ máy chủ + cảnh báo chữ ký
└── state/
    └── appStore.js                            # [MOD] Xử lý trạng thái must_change_password từ /api/v1/auth/me & login

tests/
├── ga_cli_and_security_hardening_test.rs      # [NEW] Kiểm thử CLI chỉ-đọc, mã thoát, non-TTY, vé ?ticket=, chặn ?token=, must_change_password
├── ga_lifecycle_sandbox_test.rs               # [NEW] Kiểm thử ma trận lỗi preflight, UndoStack hoàn tác, install -> repair -> uninstall 0 artifact sót
└── ga_signed_updater_and_rollback_test.rs     # [NEW] Kiểm thử lịch địa phương, từ chối gói thiếu/sai chữ ký ed25519, stream RAM, rollback <= 60s
```

**Structure Decision**: Giữ nguyên kiến trúc dự án đơn thể 1 binary Rust nhúng sẵn `web/` tại thư mục gốc (`src/`, `web/`, `migrations/`, `deploy/`, `tests/`), áp dụng triệt để quy tắc **1 Tính năng = 1 File** cho toàn bộ mô-đun mới trong khi giữ nguyên vẹn các mô-đun lõi ghi hình và phát lại đang chạy ổn định.

## Incremental Delivery Roadmap (Chuẩn Nguyên Tắc VI)

Mỗi giai đoạn dưới đây biên dịch thành **1 binary hoàn chỉnh chạy độc lập** và vượt qua toàn bộ kiểm thử trước khi sang giai đoạn kế tiếp:

- **Giai đoạn 0 (Đo Baseline Thực nghiệm)**: Dựng kịch bản đo và ghi nhận bộ số liệu gốc của `v1.7.0` trên cấu hình `1 CPU / 1 GB RAM, 4 camera 1080p` (kích thước binary, RSS RAM, `% CPU`, số lần đánh thức/giây, thời gian tắt tuần tự và khoảng hở ghi hình `p50`/`p95` khi restart) để làm mốc đối chiếu khách quan.
- **Giai đoạn 1 (Loại bỏ TUI/Windows, CLI Chỉ-đọc, `flock`, `schema_version` & `doctor`)**: Xóa sạch TUI + Windows, triển khai bảng mã thoát `0..=6`, `SqlitePool::open_readonly`, khóa `flock`, `schema_migrator` (`0003`), `swatch doctor` và `completion bash|zsh`.
- **Giai đoạn 2 (`swatch install` Nguồn Sự thật Duy nhất, `InstallManifest` & Bootstrap Mỏng)**: Triển khai `install_manifest.rs`, `cli_install.rs` (preflight, tự chọn cổng, cài gói tối thiểu, `UndoStack` hoàn tác, nhật ký `/var/log/swatch/install-*.log`, mật khẩu `admin` TTY/non-TTY + `ForcePasswordChangeModal.jsx`) và thu gọn `deploy/install.sh`.
- **Giai đoạn 3 (`swatch uninstall`, `swatch repair` & Kiểm thử Vòng đời `0 Artifact Sót`)**: Nâng cấp `cli_uninstall.rs` đọc `install-manifest.json`, hỏi `y/n` 5 nhóm dữ liệu, xóa `deploy/uninstall.sh`, triển khai `cli_repair.rs` và khóa cứng bài kiểm thử sandbox `0` artifact sót.
- **Giai đoạn 4 (Updater Ký số `ed25519`, Lịch Địa phương, `systemd.path` & Dừng Camera Song song)**: Triển khai `ed25519_verifier.rs` khóa kép, tải luồng 64 KiB, `update_scheduler.rs` (`00:00`/`12:00` + thử lại `15p`/trần `24h`), `swatch-apply.{path,service}`, sao lưu cấu hình tự động `7 bản` + nhân bản ổ rời, dừng camera song song và tự rollback `≤ 60s`.
- **Giai đoạn 5 (Cứng hóa Xác thực, `sd_notify`, Tự cứu Kẹt Ghi hình `3 Phút` & Khởi tạo Kho Sạch `1.0.0 GA`)**: Xóa `?token=`/`?api_key=` + thêm `stream_ticket_service.rs`, cắt `sudo -n` trong `storage_grant.rs`, gỡ bỏ hoàn toàn `"direct-experimental"` WebRTC, gộp timer + `systemd_notify.rs` + chống kẹt ghi hình `3 phút` + cô lập Luma Motion, đo lại toàn bộ số liệu sau tối ưu, làm mới `CHANGELOG.md` & đủ 6 tệp tài liệu gốc cho mốc khởi đầu sạch `v1.0.0` (sẵn sàng chuyển sang kho `SWatch` mới tinh sau khi đổi tên kho thử nghiệm cũ) + `.github/workflows/release.yml` ký số và nghiệm thu **GA Release Gate**.

## Complexity Tracking

> **Không có bất kỳ vi phạm nào đối với Constitution `v1.2.0`** — mọi thiết kế đều làm giảm độ phức tạp tổng thể (xóa bỏ 3 crate TUI, xóa toàn bộ mã FFI Windows, xóa nhánh WebRTC thử nghiệm chưa mã hóa, xóa `sudoers` wildcard và hợp nhất vòng đời về một nguồn sự thật duy nhất trong Rust).
