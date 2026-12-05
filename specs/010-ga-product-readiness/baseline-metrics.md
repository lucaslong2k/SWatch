# Baseline Metrics — SWatch v1.7.0 vs 1.0.0 GA

**Ngày đo**: 2026-12-05 | **Máy đo**: Linux `aarch64`, so sánh `target/release/swatch` bản `v1.7.0` gốc trước nâng cấp và bản `1.0.0 GA` khóa đúng cấu hình `[profile.release]` (`opt-level = "s"`, `lto = "thin"`, `codegen-units = 1`, `panic = "abort"`, `strip = true` theo Hiến pháp Nguyên tắc I), gỡ bỏ TUI/Windows/`rayon` khỏi `sysinfo`, nén trước tài nguyên Web SPA (`web/dist/*.gz`) phục vụ zero-copy từ `embedded_ui.rs`, chuyển bộ lọc log sang `tracing_subscriber::filter::Targets`, hợp nhất timer nền (gỡ `spawn_hardware_profile_ticker` `3 s`), dừng song song camera kèm giới hạn chờ `TEARDOWN` `800 ms` và cô lập Luma Motion.

## 1. So sánh kích thước nhị phân & trạng thái nhàn rỗi (`v1.7.0` vs `1.0.0 GA`)

| Chỉ số | Baseline `v1.7.0` | `1.0.0 GA` (khóa `[profile.release]`) | Chênh lệch / Đánh giá |
|--------|-------------------|----------------------------------------|-----------------------|
| Kích thước `target/release/swatch` | 9.931.992 byte (9,47 MiB) | **9.603.288 byte (9,16 MiB)** | **-3,31% (-328.704 byte)** — Đạt `SC-006` (`<= 9.931.992 B`) & Nguyên tắc I |
| VmRSS sau 12 s khởi động (0 camera) | 36.496 kB | **22.952 kB** | **-37,11%** |
| VmRSS sau 32 s ổn định (0 camera) | 23.780 kB | **25.384 kB** (`28.581 kB` avg dưới cgroup 1 CPU) | ~25–29 MB ổn định |
| Số luồng OS (0 camera) | 7 | **5** dưới `1 CPU` (`7` trên host đa nhân, `0` threadpool `rayon`) | Không phát sinh threadpool phụ |
| CPU khi nhàn rỗi ổn định (`12 s → 32 s`, 0 camera) | ~0,3% CPU (`9 tick` / 32 s) | **`0,10% CPU`** (`1 CPU / 1 GB RAM`) | Giảm tải nền sau khi gộp timer |
| Đánh thức hệ thống khi nhàn rỗi ổn định (`12 s → 32 s`, 0 camera) | Luồng chính `29 + 6` ctxt switch + bộ hẹn giờ nền rời (`3 s` hardware ticker + watchdog riêng) | **Gộp về 1 nhịp `5 s` duy nhất**: tổng toàn tiến trình (`5` luồng) = **`7,04` lần đánh thức tự nguyện/giây** (`141` `voluntary_ctxt_switches` + `16` `nonvoluntary` trong `20,02 s`, tổng `7,84` switch/s) | Đạt `SC-007` (ổn định rất thấp trên 1 CPU) |
| Thời gian dừng dịch vụ (`SIGTERM` → thoát, 0 camera) | 53 ms | **8 ms** | **-84,91%** |
| Cô lập Luma Motion | Tuần tự, giải mã trên luồng async | `Semaphore(clamp(cpu,1,2))` + `spawn_blocking` + timeout 2,5 s + dọn tracker | Không nghẽn worker tokio |

## 2. Đo thực nghiệm có kiểm soát trên `1 CPU / 1 GB RAM` (4 luồng RTSP `1080p` H.264 15 fps)

**Cấu hình giới hạn tài nguyên**: `systemd-run --user --scope -p MemoryMax=1G -p CPUQuota=100% taskset -c 0` chạy trực tiếp binary phát hành `target/release/swatch` (`9.603.288 byte`) cùng 4 luồng RTSP `1080p` TCP interleaved + máy chủ snapshot JPEG `640×360` nội bộ.

| Tiêu chí GA | Chỉ số đo thực tế (`1 CPU / 1 GB RAM`) | Ngưỡng yêu cầu | Kết quả |
|-------------|-----------------------------------------|----------------|---------|
| **`SC-004` — Khoảng hở ghi hình khi restart (`5` vòng × `4` cam = `20` mẫu)** | `p50 = 2.055,0 ms` (`2,06 s`), **`p95 = 3.785,0 ms` (`3,79 s`)**, `max = 3.785 ms`; thời gian dừng `SIGTERM` `[865,2 .. 1.767,3] ms`; mỗi camera ghi đủ `7` phân đoạn (`per_cam_segments = {1: 7, 2: 7, 3: 7, 4: 7}`) | `p95 <= 10.000 ms` (`<= 10 s`) | **PASS** |
| **`SC-004` — Không mở phiên RTSP phụ** | `max_rtsp_concurrent_per_cam = {cam1: 1, cam2: 1, cam3: 1, cam4: 1}` | `<= 1` phiên / camera (`0` phiên phụ) | **PASS** |
| **`SC-007` — Nhàn rỗi ổn định (`0` camera, `12 s → 32 s`, `20,02 s`)** | **`0,10% CPU`**, `VmRSS avg = 28.581 kB` (`max = 36.720 kB`), `5` luồng OS, **`7,04` wakeup/s** (`141` `voluntary_ctxt_switches`, `7,84` tổng switch/s) | Số đo thực nghiệm RSS, `% CPU`, wakeup/s | **PASS** |
| **`SC-007` — Nền 4×1080p tắt Luma Motion (`20,02 s`)** | `1,10% – 1,15% CPU`, `VmRSS avg = 44.148 – 45.287 kB` (`max = 46.336 kB`), `9` luồng OS, **`209,82` wakeup/s** (`4.201` `voluntary_ctxt_switches`, `260,27` tổng switch/s cho `60 fps` RTSP + ghi đĩa) | Số đo nền 4×1080p (RSS, `% CPU`, wakeup/s) | **PASS** |
| **`SC-007` — 4×1080p bật Luma Motion (`20 s`, xử lý `42` ảnh JPEG `640×360`)** | `1,70% CPU`, `VmRSS avg = 51.706 kB` (`max = 52.676 kB`), `10` luồng OS → **chênh lệch Luma = `+0,55% CPU`** | `< 3,0% CPU` | **PASS** |
| **`SC-005` — Tải đọc `swatch status --json` `1 lần/giây` (`20 s`)** | `20/20` thành công, **`0` lỗi `SQLITE_BUSY`**, **`0` file descriptor mở ghi SQLite (`cli_write_fds = 0`)**, độ trễ CLI `p50 = 20,0 ms` / `p95 = 21,8 ms`; daemon `1,00% CPU` (`-0,15%` so với nền `1,15%`, nằm trong nhiễu đo), `VmRSS avg = 47.283 kB` (`max = 53.000 kB`) | `0` kết nối ghi SQLite, `0` `SQLITE_BUSY`, CPU/RSS nằm trong nhiễu đo | **PASS** |
