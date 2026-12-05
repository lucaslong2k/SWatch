<!--
Sync Impact Report:
- Version change: 1.1.0 → 1.2.0
- Modified principles:
  - I. Kiến trúc Tối ưu Tự nhiên, Zero-Transcode & Không Đánh đổi UX (No UX Compromise) — làm rõ phạm vi "Không Đánh đổi Trải nghiệm" chỉ áp dụng cho Web UI và luồng video (không áp dụng cho giao diện terminal đã loại bỏ theo VII.a); khẳng định Windows nằm ngoài phạm vi sản phẩm, chỉ cam kết 3 target Linux glibc 2.31+.
  - V. Bảo vệ Phần cứng Cũ, OS Disk Safety Floor & Bảo mật Hạ tầng — bổ sung bắt buộc chữ ký số ed25519 cho chuỗi cung ứng cập nhật; cấm sudoers wildcard cho lệnh có đối số tự do và yêu cầu khớp chính xác lệnh root cố định; cấm chấp nhận JWT dài hạn qua query string (dùng vé ngắn hạn một lần hoặc cookie cho WebSocket/stream); cấm ghi bí mật vào log/journald.
- Added sections:
  - Principle VII. Vận hành CLI-first & Vòng đời Cài đặt – Cập nhật – Gỡ cài đặt (Một Nguồn Sự thật) (mục a–f: CLI-only không TUI, CLI chỉ-đọc không tăng tải Daemon, Installer nguồn sự thật duy nhất, Updater 00:00/12:00 giờ địa phương + chữ ký ed25519 + systemd.path/systemd.service root oneshot + ngân sách khoảng hở ghi hình đề xuất, Uninstaller theo Install Manifest, Quy tắc đồng bộ vòng đời & kiểm thử sandbox 0 artifact sót).
- Modified supporting sections:
  - Ràng buộc Công nghệ & Bảo mật Hệ thống — thêm quản lý DB bằng bảng schema_version, khóa phạm vi build ở 3 target Linux glibc 2.31+ (loại bỏ Windows), cấm phụ thuộc thư viện TUI trong CLI.
  - Quy trình Phát triển & Tiêu chuẩn Nghiệm thu — thêm danh sách 6 tệp gốc bắt buộc, cổng phát hành GA (release gate) và yêu cầu số đo thực nghiệm trước/sau cho mọi tối ưu hiệu năng máy yếu.
  - Governance — nâng số lượng Nguyên tắc Cốt lõi từ 6 lên 7 trong Quy trình Sửa đổi và Kiểm tra Tuân thủ; cập nhật Version 1.2.0 và Last Amended 2026-12-05.
- Removed sections: None
- Synchronized templates & project docs:
  - .specify/templates/plan-template.md (cập nhật cổng kiểm tra Constitution Check theo 7 nguyên tắc v1.2.0)
  - .specify/templates/spec-template.md (bổ sung lưu ý kiểm tra ràng buộc CLI-first, bảo mật và vòng đời)
  - .specify/templates/tasks-template.md (bổ sung hạng mục kiểm chứng đồng bộ vòng đời, chữ ký số và số đo hiệu năng)
  - SWATCH-ROADMAP.md (bổ sung Giai đoạn 6 — Nâng cấp Vận hành CLI-first & Chuẩn Sản phẩm GA theo v1.2.0)
- Follow-up items for subsequent implementation phases:
  - Bổ sung các tệp gốc còn thiếu trong kho mã nguồn (`LICENSE`, `SECURITY.md`, và `SYSTEM_DEPS.md`).
  - Thực hiện Giai đoạn 0 (đo baseline RSS, CPU và khoảng hở ghi hình khi restart trên 1 core / 1 GB RAM, 4 camera 1080p) để hiệu chỉnh chính thức ngân sách khoảng hở ghi hình đề xuất (p95 <= 10 s, mở rộng <= 6 s).
  - Lập đặc tả và triển khai lần lượt các gói công việc loại bỏ TUI/Windows, chuẩn hóa CLI chỉ-đọc, `schema_version`, `swatch install`/`uninstall`/`repair` theo Install Manifest và Updater có chữ ký `ed25519` qua `/speckit-specify`.
-->

# SWatch Constitution

## Core Principles

### I. Kiến trúc Tối ưu Tự nhiên, Zero-Transcode & Không Đánh đổi UX (No UX Compromise)

- Core SWatch BẮT BUỘC đóng gói thành **1 file binary Rust duy nhất** (Rust 2024 Edition, sử dụng
  `mimalloc` làm global memory allocator), nhúng toàn bộ tài nguyên tĩnh của giao diện Web SPA
  (**Preact 10.25 + `@preact/signals` 2.0 + Tailwind CSS v4 + Vite 6**, chuẩn ES Module
  `"type": "module"`) thông qua `rust-embed`.
- Luồng ghi hình và phát lại mặc định BẮT BUỘC hoạt động ở chế độ **100% Zero-Transcode
  Passthrough** (0% CPU video transcoding trong Core).
- **Không Đánh đổi Trải nghiệm (No UX Compromise):** Tuyệt đối **KHÔNG đặt các con số ép trần dung
  lượng UI bundle hay MB RAM cứng** làm lý do cắt giảm tính năng, thẩm mỹ giao diện, độ mượt
  Timeline 60fps hay khả năng hỗ trợ camera 2K/4K bitrate cao. Sự nhẹ nhàng của SWatch đạt được tự
  nhiên từ kiến trúc không transcode, Single-Ingest 1-ra-N, Async Streaming I/O và Lazy-load chunk
  trên Web UI. Nguyên tắc này áp dụng cho **Web UI và luồng video**; **KHÔNG áp dụng cho giao diện
  terminal** (mọi giao diện TUI/tương tác trên terminal đã bị loại bỏ theo Nguyên tắc VII.a).
- **Thích ứng Phần cứng Tự động (Adaptive Hardware Scaling):**
  - Trên **Máy yếu / Laptop cũ / CPU cổ (Intel Core 2 Duo, Celeron, Atom, Raspberry Pi cũ, 1–2
    Core, RAM hạn chế)**: Tự động tắt decode phụ khi không cần, giới hạn `WorkerPool` tối đa **1
    tác vụ nền nặng** cùng lúc (`max(1, num_cpus / 2)`) theo hàng đợi FIFO và tự thu hẹp bộ đệm
    khi `% RAM trống` xuống thấp.
  - Trên **Máy chủ đa nhân / nhiều RAM**: Tự động mở rộng đa luồng `WorkerPool` (`num_cpus / 2`)
    cho Export, S3 Upload, ONVIF Probe và xử lý snapshot/motion song song.
- Cấu hình build release (`[profile.release]`) BẮT BUỘC khóa cứng `opt-level = "s"`, `lto = "thin"`,
  `codegen-units = 1`, `panic = "abort"`, `strip = true`.
- Pipeline cross-compile BẮT BUỘC sử dụng `cargo-zigbuild` nhắm tới **3 target Linux `glibc 2.31+`
  chính thức duy nhất** (tránh `musl` để không xung đột linker với `mimalloc` và `rusqlite`
  bundled, đồng thời dùng `portable-atomic` cho bộ đếm `u64` trên 32-bit; **Windows nằm ngoài phạm
  vi sản phẩm** — khay hệ thống Windows, nhánh `cfg(windows)` và job build Windows bị loại khỏi sản
  phẩm):
  - `x86_64-unknown-linux-gnu.2.31`
  - `aarch64-unknown-linux-gnu.2.31`
  - `armv7-unknown-linux-gnueabihf.2.31`

*Lý do: Đảm bảo SWatch vận hành mượt mà trên phần cứng tận dụng (máy cũ, laptop hỏng màn, Pi đời
cũ) lẫn máy chủ hiện đại mà không bao giờ hy sinh chất lượng UI/UX hay tính đầy đủ của hệ thống.*

### II. Power-Loss-Safe Micro-fMP4, Rào chắn Codec & SQLite WAL (`DbBatchWriter`)

- Mọi bản ghi video trên đĩa BẮT BUỘC lưu dưới định dạng **Hybrid Micro-fMP4 Rolling File** chuẩn
  ISO BMFF (đầu mỗi file `.mp4` ~60s ghi sẵn `ftyp + moov + mvex`, sau đó flush độc lập từng GOP
  `moof + mdat` mỗi 2–4 giây kèm Staggered Rotation lệch pha giữa các camera), đảm bảo rút ổ đĩa
  cắm sang máy khác vẫn mở trực tiếp được bằng VLC/FFmpeg mà không cần DB.
- **Tự tách Segment tức thì khi đổi tham số Codec (`SPS/PPS/VPS` Change):** Nếu camera thay đổi độ
  phân giải, FPS hoặc tham số `SPS/PPS/VPS` giữa chừng (ví dụ khi chuyển chế độ ngày/đêm hoặc đổi
  cấu hình luồng), `StorageSegmentWriter` BẮT BUỘC đóng ngay segment Micro-fMP4 hiện tại
  (`finalize_segment`) và mở segment mới với hộp `ftyp + moov` cập nhật; tuyệt đối CẤM ghi chung
  hai cấu hình codec khác nhau vào cùng một file.
- **Khôi phục Tự động sau Cúp điện (`StartupCrashRecovery`):** Khi khởi động, hệ thống BẮT BUỘC
  quét các bản ghi `status = 'in_progress'`, duyệt tuần tự các hộp `moof + mdat`, dùng
  `ftruncate()` cắt bỏ phần byte ghi dở của fragment cuối cùng bị đứt quãng, tính lại
  `duration_ms` cùng `gop_index_blob` và chuyển sang `status = 'recovered'` (chỉ mất tối đa 1–3s
  đang nằm trên RAM trước khi mất điện).
- **Rào chắn Tương thích Audio G.711 & Video H.265 trên MSE & Playback:**
  - Vì HTML5 MSE không hỗ trợ G.711 thô (`alaw`/`ulaw`) trong fMP4, đối với **Live View qua WS MSE**,
    hệ thống **tuyệt đối CẤM mux G.711 thô vào fMP4** (chỉ mux chung audio vào fMP4 nếu là `AAC` hoặc
    `Opus`; với `G.711`, chỉ mux Video-only vào fMP4 để chống lỗi đen màn hình `SourceBuffer` và tách
    audio G.711 qua kênh WebAudio PCM riêng, trong khi trên đĩa vẫn ghi đầy đủ audio gốc).
  - Đối với **Recorded Playback / Public Share** (`<video>`), hệ thống thực hiện **remux không mất dữ
    liệu G.711 -> `fLaC` (`dfLa`)** trên luồng để trình duyệt hiện đại phát đồng bộ A/V bằng 1 thẻ
    `<video>` duy nhất; với các phiên bản Safari/WebKit cũ không hỗ trợ FLAC-in-MP4, giao diện tự
    động chuyển sang `?audio=strip` kết hợp kênh đồng bộ PCM WAV (`/audio.wav`). Riêng endpoint
    `/api/v1/streams/{id}/live.mp4` phục vụ native client (`libmpv`/`media_kit`/`ffplay`) nên giữ
    nguyên audio gốc (và tự động cắt G.711 khi truyền `?mse=1`).
  - Frontend BẮT BUỘC kiểm tra `MediaSource.isTypeSupported()` cho H.265 (HEVC) trước khi phát để
    tự động fallback mượt sang Sub-stream H.264 hoặc Snapshot khi trình duyệt không có bộ giải mã
    HEVC.
- **Hợp nhất SQLite WAL & `DbBatchWriter`:** Toàn bộ metadata, phân quyền, lịch ghi, sự kiện và
  cấu hình BẮT BUỘC hợp nhất trong **1 file `swatch.db` duy nhất** (`rusqlite` bundled, chế độ
  `WAL`, `synchronous = NORMAL`, `busy_timeout = 10000`) với mô hình **1 Actor ghi theo lô duy nhất
  (`DbBatchWriter`)** gom transaction mỗi 500ms–1s kết hợp Multi-Reader Pool và Covering Indexes
  (`idx_segments_cover`, `idx_prune`). Tuyệt đối **CẤM dùng `sqlx`, ORM nặng hoặc DB ngoài
  (MySQL/PostgreSQL/MongoDB)**.

*Lý do: Bảo toàn tối đa bằng chứng video khi mất điện đột ngột không có UPS, triệt tiêu 100% lỗi
`SQLITE_BUSY` khi ghi 24/7 đa camera và ngăn chặn lỗi đen màn hình trên trình duyệt với các dòng
camera IP giá rẻ.*

### III. Single-Ingest 1-ra-N, Pre-Record Theo Thời lượng/GOP & Async Streaming I/O

- **Single-Ingest 1-ra-N:** Mỗi stream (Main/Sub) của một camera chỉ được mở **duy nhất 1 kết nối
  RTSP** tới `MediaHub` thông qua `CameraIngestWorker` (mặc định dùng Pure-Rust `retina`, cho phép
  cấu hình `ingest_engine = retina | ffmpeg_fallback | go2rtc` riêng từng camera dị biệt). Tuyệt
  đối **CẤM mở thêm kết nối RTSP về camera** khi có thêm tab Live View, người xem mới hoặc plugin.
- **Xử lý Camera Giá rẻ & Chống Treo Phiên:** Hệ thống BẮT BUỘC ưu tiên thương lượng `TCP
  Interleaved` (fallback `UDP`), sửa lỗi RTP timestamp nhảy lùi, quản lý phiên bằng
  `retina::client::SessionGroup` (đợi `TEARDOWN` xong mới mở kết nối mới kèm Exponential Backoff
  `1s..30s`) và áp dụng **Stale Stream Watchdog (`15s`)** để tự ngắt và kết nối lại khi luồng RTP
  treo ngầm.
- **Pre-Record Theo Thời lượng & GOP:** `PreRecordRingBuffer` trong RAM BẮT BUỘC tính theo **thời
  lượng & số GOP hoàn chỉnh** (mặc định `5–10 giây` hoặc tối thiểu **2 GOP hoàn chỉnh** bắt đầu từ
  Keyframe để hỗ trợ mượt cả camera 2K/4K và bơm ngay GOP gần nhất cho client Live View mở hình tức
  thì), kèm **ngưỡng bảo vệ mềm tự động theo `% RAM trống thực tế của máy`** và cho phép người dùng
  tùy chỉnh trong Settings.
- **Async Streaming I/O Toàn diện:** Mọi tác vụ Playback, Export clip (ưu tiên nối trực tiếp các
  fragment `moof + mdat` có cập nhật `mfhd`/`tfdt`, kèm tùy chọn `VirtualMp4Splicer` xuất Standard
  Unfragmented MP4 0-byte file tạm cho clip ngắn gửi Telegram/Zalo/Mobile) và đồng bộ S3 Offsite
  BẮT BUỘC thực thi qua **Async Streaming I/O** (`AsyncRead` / `AsyncWrite` / `pread` theo offset
  từ `gop_index_blob`). Tuyệt đối **CẤM đọc hoặc giữ trọn bộ file video lớn trong RAM**.

*Lý do: Tránh làm sập chip của các camera IP giá rẻ (vốn chỉ chịu được 2–4 phiên RTSP), hiển thị
Live View tức thì không chờ đợi và ngăn chặn nguy cơ tràn RAM (OOM) khi tua/xuất video dài.*

### IV. Ranh giới Lai 80/20 & Cách ly Tuyệt đối Plugin Ngoài (Recording First)

- **Core Pure Rust Không Nhúng C++ AI / `.so`:** Tuyệt đối **CẤM nhúng các runtime AI/Computer
  Vision C++ nặng** (OpenCV, ONNXRuntime, PyTorch, TensorFlow) hoặc nạp shared library động (`.so`)
  qua `libloading` vào bên trong Core binary.
- **Motion Detection Siêu Nhẹ Trong Core:** Phát hiện chuyển động nội bộ BẮT BUỘC ưu tiên theo 3
  tầng tiết kiệm CPU: (1) ONVIF PullPoint / Metadata Events (~0% CPU), (2) Bitstream Keyframe /
  Bitrate Spike Heuristic (< 0.5% CPU), và (3) Sub-stream Snapshot / Keyframe Luma Grid Diff ở tốc
  độ 1–2 FPS (< 3% CPU). Tuyệt đối CẤM giải mã liên tục 15–30 FPS trên CPU trong Core.
- **Giao thức External Plugin & Cách ly Lỗi (Recording First):** Mọi tác vụ AI/Vision nâng cao
  (`CodeProject.AI`, `swatch-ai-plugin` sidecar, Vision API), kênh thông báo (`Telegram`, `Zalo`
  Bot/OA/Bridge, `Discord`, `Webhook`, `MQTT`), lưu trữ đám mây (`S3CompatibleStorage` đẩy
  snapshot/clip sự kiện lên R2/S3) và `go2rtc` sidecar BẮT BUỘC giao tiếp qua `EventBus` và
  `ExternalPluginManager` với:
  - Hàng đợi **`Drop-Oldest` dung lượng 1 (`watch` / `mpsc(1)`)** kèm giới hạn `max_fps`.
  - **Timeout cứng** cho từng yêu cầu (mặc định `2.000ms`).
  - **Circuit Breaker** tự động ngắt tạm thời (`30s`) khi plugin lỗi liên tiếp 5 lần.
- **Luồng ghi hình 24/7 là bất khả xâm phạm:** Plugin ngoài bị chậm, quá tải, treo hoặc sập tuyệt
  đối KHÔNG được làm chặn, trễ hoặc rớt bất kỳ frame nào của luồng ghi hình chính.

*Lý do: Giữ Core binary luôn gọn nhẹ, ổn định, cross-compile sạch 100% trên mọi kiến trúc đồng thời
mở rộng không giới hạn sức mạnh AI/Cloud khi phần cứng cho phép.*

### V. Bảo vệ Phần cứng Cũ, OS Disk Safety Floor & Bảo mật Hạ tầng

- **OS Disk Safety Floor (Sàn An toàn Ổ đĩa Hệ điều hành):** Mỗi `storage_volume` (đặc biệt khi
  nằm chung phân vùng với `/`) BẮT BUỘC gắn tệp định danh `.swatch_volume_meta` (chống ghi nhầm vào
  `/` khi tuột ổ USB/HDD rời) và thiết lập sàn trống tối thiểu (`min_free_percent` mặc định
  **5–10%** hoặc `reserved_free_bytes` theo GB cấu hình được). Khi dung lượng trống chạm sàn,
  `StoragePruner` BẮT BUỘC ép dọn ngay các segment cũ nhất không gắn cờ `is_pinned`; nếu không đủ
  dung lượng giải phóng, hệ thống BẮT BUỘC tạm dừng ghi hình trên volume đó và phát cảnh báo khẩn
  cấp, tuyệt đối không để đầy 100% làm treo OS hoặc hỏng SQLite.
- **2-Tier Retention & Pin/Lock Bằng chứng:** Hệ thống BẮT BUỘC phân biệt thời gian lưu video liên
  tục (`retention_continuous_days`) và video sự kiện (`retention_event_days`), đồng thời miễn trừ
  tuyệt đối mọi segment/event có cờ `is_pinned = 1` khỏi bộ dọn dẹp FIFO tự động.
- **Giám sát Laptop AC/Pin (Built-in UPS) & S.M.A.R.T Watchdog:** `HardwareWatchdog` BẮT BUỘC đọc
  trực tiếp `/sys/class/power_supply/` (0 subprocess):
  - Khi mất điện lưới (`AC online: 1 → 0`): Phát cảnh báo tức thì, đẩy gấp clip sự kiện đang chờ
    lên S3/R2 và bật **Eco Power-Save Mode** (tạm dừng AI/Motion phần mềm nặng, giữ ghi hình
    passthrough).
  - Khi pin yếu (`< 10%`): Thực hiện **Emergency Battery Flush** (flush toàn bộ fragment đang mở +
    `PRAGMA wal_checkpoint(TRUNCATE)`) trước khi sập nguồn.
  - Định kỳ kiểm tra nhiệt độ CPU và chỉ số S.M.A.R.T ổ cứng cũ để cảnh báo sớm nguy cơ hỏng đĩa.
- **Bảo mật Hạ tầng, Reverse Proxy & Per-Camera RBAC:**
  - Hỗ trợ `trusted_proxies` (phân giải đúng `X-Forwarded-For` / `X-Forwarded-Proto` sau Nginx,
    Cloudflare Tunnel, Tailscale).
  - Mọi tính năng dò quét/probe URL camera BẮT BUỘC đi qua bộ lọc chống SSRF `ssrf_guard` (cho phép
    dải LAN `10/8`, `172.16/12`, `192.168/16`, chặn loopback/link-local `169.254/16`/`0.0.0.0/8`).
  - Mật khẩu camera, TOTP secret và cấu hình nhạy cảm của plugin BẮT BUỘC mã hóa bằng
    `AES-256-GCM`; mật khẩu người dùng băm bằng `Argon2id` giới hạn qua `Semaphore(2)`.
  - Toàn bộ REST API (`/api/v1/*`) và WebSocket BẮT BUỘC áp dụng xác thực JWT / API Key kết hợp
    **Per-Camera RBAC** (`camera_permissions`: `can_view_live`, `can_view_playback`, `can_export`,
    `can_ptz`, `can_configure`).
  - Chuỗi cung ứng cập nhật BẮT BUỘC xác thực chữ ký số `ed25519` (xem Nguyên tắc VII.d); tuyệt đối
    **CẤM sử dụng `sudoers` wildcard (`*`)** cho bất kỳ lệnh nào có đối số tự do, và mọi lệnh chạy
    bằng quyền `root` được kích hoạt từ tiến trình `swatch` BẮT BUỘC khớp chính xác lệnh cố định
    được phép (hoặc thực thi qua đơn vị `systemd` chạy `root` tự xác thực chữ ký độc lập).
  - Tuyệt đối **CẤM chấp nhận JWT dài hạn qua query string** (`?token=...`); các kết nối WebSocket
    và media stream BẮT BUỘC sử dụng **vé ngắn hạn dùng một lần (short-lived single-use ticket)**
    hoặc cookie phiên.
  - Tuyệt đối **CẤM ghi bí mật** (mật khẩu, token, API key, khóa mã hóa/ký số) vào tệp log hoặc
    `journald`.

*Lý do: Tận dụng tối đa pin laptop cũ làm UPS tự nhiên, bảo vệ hệ điều hành không bao giờ chết vì
tràn ổ đĩa và đảm bảo an toàn chuỗi cung ứng lẫn xác thực khi vận hành qua mạng nội bộ hoặc truy
cập từ xa.*

### VI. Quy tắc 1-1-1, Strict DRY (`utils/`), Nghiệm thu Incremental & Tính năng Thực dụng Ngày đầu

- **Quy tắc 1-1-1 Bắt buộc cho cả Backend (Rust) và Frontend (Preact ES Module):**
  **1 Tính năng = 1 Struct/Class/Component = 1 File riêng biệt** theo từng domain module. Tuyệt đối
  không tạo "God File" hay nhồi nhét nhiều struct/component nghiệp vụ vào chung một file.
- **Strict DRY & Zero Dead Code:** Mọi logic xuất hiện từ lần thứ 2 trở lên (`api_response`,
  `crypto_helper`, `path_validator`, `http_client`, `command_runner`, `s3_sigv4`, `ssrf_guard`,
  `time_formatter`, `polygon_math`, `apiClient.js`, `wsClient.js`, `mseCapabilities.js`, `i18n.js`)
  BẮT BUỘC tách ngay vào `src/utils/` hoặc `web/src/utils/`. Xóa sạch mọi biến, hàm, lệnh
  `import`/`use` dư thừa hoặc code đã comment ngay sau mỗi lần chỉnh sửa.
- **5 Tiện ích Thực dụng Bắt buộc trong Core:**
  1. **ONVIF `SetSystemDateAndTime`:** Tự động đồng bộ giờ UTC xuống camera khi thêm mới, định kỳ
     và sau khi kết nối lại (kèm dò tự động 3 tầng hỗ trợ port `2020` Tapo, `5000` Yoosee và 25+
     mẫu chữ ký RTSP theo hãng).
  2. **Lịch ghi hình linh hoạt (`record_schedule_json`):** Cấu hình chế độ ghi theo từng thứ/khung
     giờ trong tuần.
  3. **Backup & Restore Cấu hình 1 chạm:** Xuất/nhập trọn bộ cấu hình hệ thống (trừ dữ liệu video)
     trong 1 file duy nhất để di chuyển hoặc khôi phục máy chủ tức thì.
  4. **Chế độ `Home / Away / Night` & `Snooze` 1 chạm:** Chuyển nhanh profile cảnh báo và tạm tắt
     thông báo trên Dashboard hoặc qua MQTT.
  5. **Chế độ Kiosk / TV Wall Display:** Toàn màn hình, ẩn thanh điều hướng, tự động reconnect mượt
     và lưu bố cục lưới riêng theo từng thiết bị.
- **Nghiệm thu Incremental Binary:** Mỗi giai đoạn trong `SWATCH-ROADMAP.md` BẮT BUỘC đóng gói thành
  1 file binary hoàn chỉnh, chạy độc lập và vượt qua toàn bộ bài kiểm thử thực tế của giai đoạn đó
  (bao gồm bài test `kill -9` tiến trình khi đang ghi hình để nghiệm thu `StartupCrashRecovery`
  ngay từ Giai đoạn 1) trước khi chuyển sang giai đoạn kế tiếp.

*Lý do: Đảm bảo mã nguồn sạch, dễ mở rộng lâu dài và sản phẩm giải quyết triệt để các nỗi đau thực
tế của người dùng camera ngay từ phiên bản đầu tiên.*

### VII. Vận hành CLI-first & Vòng đời Cài đặt – Cập nhật – Gỡ cài đặt (Một Nguồn Sự thật)

- **a) CLI-only, không TUI:**
  - Tuyệt đối **CẤM mọi giao diện terminal toàn màn hình hoặc tương tác** (alternate screen, raw
    mode, menu chọn số, spinner, ký tự vẽ khung box-drawing) và **CẤM mọi thư viện TUI**
    (`ratatui`, `crossterm`, `cursive`, `tui-rs`…) trong Core.
  - Giao diện vận hành duy nhất ngoài Web UI BẮT BUỘC là **CLI kiểu Unix**: một lệnh thực hiện đúng
    một việc, không giữ trạng thái (stateless).
  - Đầu ra mặc định BẮT BUỘC thuần văn bản (plain text); chỉ được tô màu tối thiểu cho từ khóa trạng
    thái khi `stdout` là TTY và biến môi trường `NO_COLOR` không được đặt. Mọi lệnh đọc BẮT BUỘC có
    `--json` với schema ổn định; phân tách nghiêm ngặt `stdout` = dữ liệu, `stderr` = log/chẩn đoán;
    mã thoát chuẩn hóa và được tài liệu hóa đầy đủ. Hỗ trợ thống nhất các cờ chung: `--yes`,
    `--dry-run`, `--data-dir`, `--quiet`, `--verbose`. CLI **KHÔNG BAO GIỜ** treo chờ nhập liệu khi
    không có TTY.
  - Bộ lệnh tối thiểu BẮT BUỘC: `status`, `info`, `version`, `doctor`, `service`, `logs`, `cam`,
    `storage`, `passwd`, `user`, `config` (`get`/`set`/`backup`/`restore`), `port`, `update`,
    `install`, `uninstall`, `repair`.
- **b) CLI không được làm tăng tải Daemon:**
  - CLI BẮT BUỘC mở SQLite ở chế độ **CHỈ-ĐỌC (`SQLITE_OPEN_READ_ONLY`)**, tuyệt đối **CẤM chạy
    migration** và **CẤM mở kết nối ghi** từ CLI khi daemon đang chạy. Thao tác ghi BẮT BUỘC đi qua
    API cục bộ của daemon; chỉ được ghi trực tiếp vào DB khi daemon đã tắt và đã giữ khóa
    single-instance.
  - Tuyệt đối **CẤM vòng polling định kỳ** trong CLI; lệnh `logs -f` BẮT BUỘC theo dõi trực tiếp tệp
    (`tail`), CẤM truy vấn DB.
- **c) Cài đặt (Installer):**
  - Kịch bản `install.sh` chỉ là **bootstrap mỏng** (kiểm tra tối thiểu, tải gói, xác thực chữ ký &
    checksum, `exec swatch install`). Toàn bộ logic cài đặt BẮT BUỘC nằm trong lệnh `swatch install`
    (viết bằng Rust, nhúng sẵn template hệ thống) — đóng vai trò **NGUỒN SỰ THẬT DUY NHẤT**, kiểm
    thử tự động được trong sandbox.
  - BẮT BUỘC thực hiện preflight (`swatch doctor --preflight`) kiểm tra: quyền `root`, kiến trúc,
    `glibc >= 2.31`, `systemd`, CA certificates, dung lượng đĩa trống, RAM/cgroup, cổng HTTP (nếu
    bận → tự chọn cổng trống khác, lưu quyết định vào cấu hình và ghi log), cổng UDP `3702`/WHEP,
    trạng thái đồng bộ giờ NTP và xung đột cài đặt cũ; mỗi mục BẮT BUỘC xuất `PASS`/`WARN`/`FAIL`
    kèm hướng dẫn khắc phục.
  - Khi thiếu thư viện/công cụ hệ thống BẮT BUỘC → tự động cài đặt gói tối thiểu bằng trình quản lý
    gói phát hiện được, ghi nhận đầy đủ vào **Install Manifest** và `SYSTEM_DEPS.md` (hỗ trợ
    `--skip-deps`). Các phụ thuộc tùy chọn (`ffmpeg`, `smartctl`, `go2rtc`) chỉ được gợi ý, CẤM chặn
    quá trình cài đặt.
  - Quá trình cài đặt BẮT BUỘC đảm bảo tính **idempotent** (chạy lại = nâng cấp/sửa chữa, giữ nguyên
    dữ liệu), **có giao dịch (transactional)** (lỗi giữa chừng → tự động hoàn tác theo Install
    Manifest) và hỗ trợ `--dry-run`.
  - BẮT BUỘC ghi log chi tiết từng bước ra `/var/log/swatch/install-<thời gian>.log` đồng thời hiển
    thị trực tiếp ra màn hình; đọc lại được bằng `swatch logs --install`.
  - Tuyệt đối **CẤM để lại mật khẩu hoặc bí mật khởi tạo trong `journald` hoặc tệp log**; chỉ hiển
    thị duy nhất một lần ở cuối quá trình cài đặt hoặc ép buộc đổi mật khẩu ở lần đăng nhập đầu.
- **d) Cập nhật tự động (Updater):**
  - Mặc định **BẬT cập nhật tự động**. Lịch kiểm tra mặc định `update_check_times = ["00:00",
    "12:00"]` tính theo **GIỜ ĐỊA PHƯƠNG** của máy chủ (cấu hình được), lập lịch theo đồng hồ lịch
    (an toàn khi nhảy giờ/NTP/DST), lưu `last_check` và áp dụng jitter ngẫu nhiên `0–300 s`.
  - BẮT BUỘC xác thực **CHỮ KÝ SỐ `ed25519`** (public key nhúng cứng trong binary) cùng `SHA-256`.
    Tuyệt đối **CẤM áp dụng binary chưa xác thực chữ ký hợp lệ**, kể cả khi `SHA-256` khớp.
  - Quy trình cập nhật BẮT BUỘC: `CHECK → DOWNLOAD (stream trực tiếp xuống đĩa, CẤM giữ trọn binary
    trong RAM) → VERIFY → SELF-TEST → APPLY GATE → PRE-APPLY → SWAP nguyên tử (giữ bản .prev) →
    RESTART graceful → POST-VERIFY → ROLLBACK tự động nếu thất bại`.
  - Bản phát hành **MAJOR tuyệt đối KHÔNG tự áp dụng** (chỉ thông báo). Apply Gate BẮT BUỘC tạm hoãn
    khi đang ghi sự kiện `events_only` hoặc đang chạy tác vụ export/upload quan trọng (có giới hạn
    số lần hoãn tối đa).
  - Tuân thủ *"Luồng ghi hình 24/7 là bất khả xâm phạm"* ở mức **TỐI THIỂU HÓA**: quá trình cập nhật
    tuyệt đối **KHÔNG được mở thêm phiên RTSP trên mỗi camera** (bảo toàn Nguyên tắc III). Khoảng hở
    ghi hình do restart BẮT BUỘC có ngân sách đo được — mục tiêu đề xuất là **`p95 <= 10 s` mỗi
    camera** trên cấu hình `1 core / 1 GB RAM, 4 camera 1080p` và mục tiêu mở rộng **`<= 6 s`** *(con
    số đề xuất, sẽ hiệu chỉnh sau khi đo baseline ở Giai đoạn 0)* — đồng thời được kiểm thử tự động;
    khi tắt dịch vụ BẮT BUỘC dừng các worker camera **SONG SONG**, CẤM dừng tuần tự.
  - Migration DB BẮT BUỘC quản lý qua bảng `schema_version`, chỉ thực hiện thay đổi cộng thêm
    (additive) và tương thích ngược tối thiểu 1 phiên bản để cho phép rollback binary an toàn.
  - Áp dụng cập nhật có đặc quyền tuyệt đối **KHÔNG dùng `sudoers` wildcard** và **KHÔNG dùng
    `sudoers`**; hệ thống BẮT BUỘC sử dụng cặp đơn vị **`systemd.path` + `systemd.service` (`root`,
    `oneshot`)**: daemon (user `swatch`) chỉ ghi tệp staging, còn đơn vị `systemd` chạy quyền `root`
    tự xác thực độc lập chữ ký số `ed25519` rồi mới thay thế binary.
- **e) Gỡ cài đặt (Uninstaller):**
  - Gỡ cài đặt BẮT BUỘC là lệnh tích hợp trong CLI (`swatch uninstall`), tuyệt đối **CẤM duy trì bản
    gỡ cài đặt thứ hai bằng shell song song**.
  - BẮT BUỘC duy trì **Install Manifest** (`/var/lib/swatch/install-manifest.json`) liệt kê đầy đủ
    mọi artifact hệ thống (binary, symlink, systemd unit, cấu hình `sudoers`/polkit nếu có,
    user/group, thư mục dữ liệu, mọi volume lưu trữ bổ sung, tệp log, tệp staging cập nhật, danh
    sách gói hệ thống đã tự cài). `swatch uninstall` BẮT BUỘC đọc manifest này để luôn khớp 100%
    trạng thái thực tế.
  - BẮT BUỘC hỏi xác nhận `y/n` riêng biệt cho từng loại dữ liệu quan trọng (video đã ghi,
    ảnh/snapshot/clip bằng chứng, DB & cấu hình, nhật ký, `user/group`), mặc định là **`N`** cho dữ
    liệu hủy diệt và hiển thị rõ dung lượng/số tệp trước khi hỏi. Cờ `--yes` chỉ tự đồng ý đối với
    thành phần phần mềm hệ thống; xóa video hoặc ảnh BẮT BUỘC truyền cờ tường minh (`--purge-videos`,
    `--purge-media`). BẮT BUỘC đề nghị `config backup` trước khi xóa DB.
- **f) Quy tắc đồng bộ vòng đời:**
  - BẮT BUỘC: mọi thay đổi tạo, sửa hoặc xóa bất kỳ artifact hệ thống nào (tệp, unit, quyền, user,
    cổng, dịch vụ phụ) phải cập nhật đồng bộ **Install Manifest**, `install`, `uninstall` và
    `repair` trong **CÙNG một thay đổi**; tuyệt đối **CẤM merge** nếu thiếu.
  - BẮT BUỘC duy trì bài kiểm thử tự động vòng đời trong sandbox: chụp trạng thái hệ tệp →
    `install` → chạy → `update` (+ `rollback`) → `uninstall` toàn bộ → so sánh; kết quả BẮT BUỘC đạt
    **0 artifact sót**.

*Lý do: Triệt tiêu gánh nặng tài nguyên và bề mặt lỗi của TUI trên máy chủ yếu, chấm dứt tình trạng
lệch pha giữa cài đặt – cập nhật – gỡ cài đặt bằng một nguồn sự thật duy nhất kiểm thử được trong
sandbox, đồng thời khóa chặt an ninh chuỗi cung ứng tự động cập nhật bằng chữ ký số.*

## Ràng buộc Công nghệ & Bảo mật Hệ thống

- **100% Standalone Core & Pure-Rust TLS:** Core binary hoạt động độc lập hoàn toàn với `rustls`
  (`ring`), không phụ thuộc OpenSSL, không cần cài sẵn Python/Node.js/Docker/FFmpeg để thực hiện
  các chức năng cốt lõi (ONVIF Discovery, ghi hình Micro-fMP4, Live View MSE/WHEP/LL-HLS, Playback
  và Export).
- **Zero Shell Injection:** Tuyệt đối cấm gọi `/bin/sh -c` nối chuỗi với dữ liệu đầu vào. Mọi lệnh
  gọi tiến trình ngoài tùy chọn (`smartctl`, `ffmpeg_fallback`, `go2rtc`) BẮT BUỘC truyền tham số
  dạng mảng tách biệt qua `src/utils/command_runner.rs` và kiểm tra đường dẫn qua
  `src/utils/path_validator.rs`.
- **Chuẩn Giao diện Web & Đa nền tảng Trình duyệt:** Giao diện Web SPA BẮT BUỘC hỗ trợ song ngữ
  **Tiếng Việt / Tiếng Anh (`VI/EN`)**, giao diện **Sáng / Tối (Light / Dark Mode)** và tương thích
  responsive **0 tràn ngang** trên màn hình di động, máy tính bảng và màn hình Kiosk/TV.
- **Migration Có Phiên bản (`schema_version`):** Cơ sở dữ liệu SQLite (`swatch.db`) BẮT BUỘC quản lý
  lịch sử nâng cấp lược đồ qua bảng `schema_version` (Nguyên tắc VII.d) với quy tắc chỉ cộng thêm và
  tương thích ngược tối thiểu 1 phiên bản; chỉ tiến trình daemon khi khởi động hoặc lệnh di trú
  tường minh mới được phép nâng cấp schema.
- **Khóa Phạm vi Target Linux & CLI Không Phụ thuộc TUI:** Mục tiêu build chính thức của sản phẩm
  chỉ bao gồm **3 target Linux `glibc 2.31+`** đã quy định ở Nguyên tắc I (Windows nằm ngoài phạm vi
  sản phẩm). Tầng CLI tuyệt đối không kéo theo bất kỳ crate giao diện TUI nào.

## Quy trình Phát triển & Tiêu chuẩn Nghiệm thu

- **Cấm Code Viết Tắt:** Mọi tệp mã nguồn khi tạo mới hoặc chỉnh sửa BẮT BUỘC hoàn chỉnh 100%, chạy
  được ngay; nghiêm cấm để lại ghi chú việc dở dang hoặc đoạn mã rút gọn kiểu code cũ trong mã nguồn
  sản phẩm.
- **Kiểm thử Thực thi & Giao diện Bắt buộc:** Sau mỗi thay đổi, BẮT BUỘC chạy kiểm tra biên dịch và
  test (`cargo check`, `cargo test`, build frontend), khởi chạy thử binary để kiểm tra log thực tế,
  kiểm tra giao diện trên trình duyệt headless và **tắt đúng PID tiến trình thử nghiệm** ngay sau
  khi kiểm tra xong.
- **Quản lý Nhật ký Thay đổi & Phụ thuộc:** Mọi thay đổi mã nguồn cốt lõi BẮT BUỘC cập nhật vào
  `CHANGELOG.md` ở thư mục gốc dự án; mọi công cụ/gói hệ thống cài thêm (nếu có) BẮT BUỘC ghi vào
  `SYSTEM_DEPS.md`.
- **Hồ sơ Tệp Gốc Bắt buộc:** Thư mục gốc của dự án BẮT BUỘC có đủ 6 tệp chuẩn trước khi phát hành
  GA: `README.md`, `LICENSE`, `SECURITY.md`, `CHANGELOG.md`, `SYSTEM_DEPS.md` và
  `SWATCH-ROADMAP.md`.
- **Cổng Phát hành Sản phẩm (GA Release Gate):** Mọi bản phát hành sản phẩm (GA) BẮT BUỘC vượt qua
  đủ 4 cổng kiểm định: (1) kiểm thử vòng đời sandbox đạt 0 artifact sót (Nguyên tắc VII.f), (2) kiểm
  thử chữ ký số `ed25519` chứng minh bản cập nhật không chữ ký hoặc sai chữ ký bị từ chối tuyệt đối
  (Nguyên tắc VII.d), (3) đo thực nghiệm khoảng hở ghi hình khi restart đạt ngân sách mục tiêu, và
  (4) `cargo check`, `cargo test` cùng build Web SPA đều xanh 100%.
- **Số Đo Trước/Sau Cho Tối ưu Máy Yếu:** Mỗi cải tiến hiệu năng nhắm tới phần cứng yếu (1 core / 1
  GB RAM, CPU cổ) BẮT BUỘC kèm theo số đo thực nghiệm trước và sau thay đổi (CPU, RSS RAM, I/O hoặc
  độ trễ); tuyệt đối CẤM đưa ra nhận định cảm tính kiểu "near-zero CPU" nếu chưa đo thực tế.
- **An toàn Hệ thống:** Tuyệt đối không chạy lệnh giết tiến trình hàng loạt (`killall`, `pkill -f`,
  `pm2 kill`, `docker system prune`) hoặc can thiệp vào các dịch vụ ngoài phạm vi tiến trình thử
  nghiệm của phiên làm việc.

## Governance

- Bản Hiến pháp (Constitution) này là bộ quy tắc kiến trúc và kỹ thuật tối cao của dự án
  **SWatch**, có hiệu lực cao hơn mọi thói quen lập trình thông thường và là căn cứ bắt buộc cho
  mọi bước `/speckit-specify`, `/speckit-plan`, `/speckit-tasks`, `/speckit-analyze` và
  `/speckit-implement`.
- **Quy trình Sửa đổi (Amendment Procedure):** Mọi đề xuất thay đổi đối với 7 Nguyên tắc Cốt lõi,
  rào chắn kỹ thuật hoặc Tech Stack trong tài liệu này phải được người dùng phê duyệt rõ ràng, cập
  nhật đồng bộ với `SWATCH-ROADMAP.md` và ghi nhận đầy đủ trong báo cáo đồng bộ phiên bản.
- **Chính sách Đánh số Phiên bản (Versioning Policy):** Tuân theo Semantic Versioning
  (`MAJOR.MINOR.PATCH`):
  - `MAJOR`: Thay đổi hoặc loại bỏ nguyên tắc kiến trúc cốt lõi hoặc rào chắn kỹ thuật bất khả xâm
    phạm.
  - `MINOR`: Bổ sung nguyên tắc mới, mở rộng kiến trúc thích ứng phần cứng, thêm Trait chuẩn hoặc
    quy định kiểm thử/vận hành mới.
  - `PATCH`: Tinh chỉnh câu chữ, làm rõ nghĩa mà không làm thay đổi quy tắc kỹ thuật.
- **Kiểm tra Tuân thủ (Compliance Review):** Mọi bản đặc tả (`spec.md`), kế hoạch kỹ thuật
  (`plan.md`), danh sách tác vụ (`tasks.md`) và mã nguồn thực thi đều phải được đối chiếu trực tiếp
  với 7 Nguyên tắc Cốt lõi của Hiến pháp này trước khi nghiệm thu.

**Version**: 1.2.0 | **Ratified**: 2026-11-27 | **Last Amended**: 2026-12-05
