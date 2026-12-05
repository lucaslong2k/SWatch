# 🦀 SWATCH — BẢN THIẾT KẾ KIẾN TRÚC & LỘ TRÌNH NVR/VMS SIÊU NHẸ BẰNG RUST

> **Dự án:** `SWatch` (Self-hosted Network Video Recorder & VMS viết bằng Rust) · **Phiên bản hiện hành:** `v1.0.0 GA`  
> **Triết lý cốt lõi:** Tận dụng tối đa **máy chủ cũ, PC/laptop lỗi thời hỏng màn, CPU cổ (Intel Core 2 Duo / Celeron / Atom / Raspberry Pi cũ), RAM hạn chế** thông qua **100% Zero-Transcode Passthrough**, **Single-Ingest 1-ra-N** và **Power-Loss-Safe Recording**, đồng thời tự động bung hiệu năng (**Adaptive Hardware Scaling**) trên máy chủ đa nhân, nhiều RAM, có iGPU/GPU hoặc AI accelerator.  
> **Nguyên tắc Kiến trúc Tối ưu Tự nhiên (Architectural Efficiency, No UX Compromise):** **Không bao giờ đánh đổi trải nghiệm người dùng, thẩm mỹ UI, độ mượt Timeline hay tính đầy đủ tính năng** để chạy theo một con số dung lượng bundle hay RAM giả định cứng. Độ nhẹ của SWatch đến tự nhiên từ kiến trúc: **0% CPU transcode** khi ghi, **Single-Ingest 1-ra-N**, **Async Streaming I/O** (không đọc cả file lớn vào RAM) và **Lazy-load chunk** trên Web UI.

---

## 1. KHẢO SÁT THỰC TẾ CÁC DỰ ÁN THAM KHẢO (READ-ONLY AUDIT)

Qua khảo sát trực tiếp mã nguồn tại `/home/ubuntu/rust/swatch/*` và đối chiếu kiến trúc thực tế của dự án chị em `/home/ubuntu/rust/spanel/spanel-core`, dưới đây là tổng hợp các tinh hoa cần kế thừa và các điểm nghẽn/bẫy kỹ thuật phải tránh tuyệt đối:

### 1.1. Bảng Tổng hợp Đánh giá Các Kho Mã nguồn Tham khảo

| Dự án (Ngôn ngữ) | Đường dẫn đã khảo sát | Tinh hoa Kiến trúc cần Kế thừa | Điểm nghẽn / Bẫy Kỹ thuật cần Tránh |
| :--- | :--- | :--- | :--- |
| **`moonfire-nvr`** *(Rust)* | `server/src/stream.rs`, `streamer.rs`, `mp4.rs`, `server/db/schema.sql`, `design/schema.md` | - Dùng `retina` kéo RTSP over TCP/UDP với **0% transcode**, quản lý `SessionGroup` để dọn phiên RTSP treo.<br>- **Staggered Rotation** (`rotate_offset_sec` lệch pha giữa các camera) tránh bão disk seek trên HDD cơ.<br>- **Covering Index** (`recording_cover`) và **Virtual MP4 Splicing** (`ftyp + moov + mdat`) phục vụ HTTP Range & export tức thì.<br>- Xử lý `PIXEL_ASPECT_RATIOS` cho sub-stream anamorphic (704x480, 640x352...) và `DirMeta` UUID đồng bộ giữa DB với thư mục ổ đĩa. | - File sample thô trên đĩa là raw `mdat` không có header MP4 → không mở trực tiếp được bằng VLC/FFmpeg nếu tháo ổ cứng sang máy khác thiếu DB.<br>- Chưa hỗ trợ ghi Audio trong thiết kế chính (`design/schema.md`).<br>- Segment 60s không checkpoint giữa chừng → mất điện đột ngột có thể mất tới 60 giây video cuối (`Non-goals` trong `design/schema.md`). |
| **`sentryshot`** *(Rust 2024)* | `Cargo.toml`, `src/monitor/source.rs`, `recorder.rs`, `recording/video.rs`, `plugin/plugin.rs`, `hls/`, `streamer/boxes.rs` | - Stack `axum 0.8 + tokio + retina` chuẩn Rust 2024.<br>- State machine `RecordingSession` (`AlwaysRecord` / `NotRecording` kích hoạt theo event kèm timer gia hạn và pre-record segment).<br>- Pure-Rust ISO BMFF box muxer (`src/streamer/boxes.rs`) và LL-HLS segmenter (`src/hls/`). | - Dùng `libloading` nạp plugin dạng shared library `.so` (`libsentryshot_*.so`) → dễ gãy ABI, khó cross-compile static/portable.<br>- Không dùng SQLite mà lưu file `<id>.mdat` + `<id>.meta` kèm `recdb/crawler.rs` quét thư mục phẳng → chậm I/O khi có hàng trăm nghìn clip.<br>- Nhúng C-binding `sentryshot_ffmpeg_h264` ngay trong core `monitor/source.rs`; chưa hỗ trợ ghi Audio (`src/recording/readme.txt`). |
| **`retina`** *(Pure Rust)* | `Cargo.toml`, `src/lib.rs`, `src/codec/` | - Thư viện RTSP 1.0 + RTP/RTCP **100% Pure Rust**, hỗ trợ sẵn `h264`, `h265` (mặc định), `aac`, `opus`, `g723`, `simple_audio` (G.711 PCMU/PCMA), `jpeg` và `onvif` metadata.<br>- Chống lỗi RTP timestamp nhảy lùi của camera giá rẻ (`InitialTimestampPolicy`, `enforce_timestamps_with_max_jump_secs`), trích xuất trực tiếp `VideoParameters::mp4_sample_entry()` và `rfc6381_codec()`. | - Chỉ là thư viện client/demuxer RTSP; không kèm ONVIF discovery, storage hay server re-stream → SWatch cần bọc lớp `CameraIngestWorker` + `MediaHub` + reconnect watchdog ở trên. |
| **`go2rtc`** *(Go)* | `pkg/mp4/muxer.go`, `pkg/onvif/client.go`, `envelope.go`, `auth.go`, `pkg/webrtc/` | - Bộ đóng gói fMP4 MSE (`ftyp + moov + mvex` và `moof + mdat`) siêu gọn, xử lý quirk thời lượng frame cho Safari/QuickTime và fallback SPS/PPS.<br>- **ONVIF SOAP Client tối giản** (~300 dòng trong `pkg/onvif/`): tự tạo `wsse:UsernameToken PasswordDigest` (SHA-1 + Base64) mà không cần sinh code WSDL nặng nề.<br>- Hỗ trợ rộng rãi giao thức camera độc quyền (Tapo, Tuya, HomeKit, DVRIP/XMeye). | - Viết bằng Go (không nhúng trực tiếp vào single-binary Rust). SWatch sẽ **chuyển ngữ 100%** thuật toán `pkg/onvif` & `pkg/mp4` sang Pure Rust, và chỉ giữ `go2rtc` làm **Optional Sidecar** cho nhóm ~2% camera dùng giao thức đóng phi-RTSP. |
| **`agent`** *(Kerberos.io - Go)* | `machinery/src/onvif/discovery.go`, `brands.go`, `events.go` | - **Discovery đa tầng xuất sắc:** kết hợp `WS-Discovery` multicast + quét cổng TCP có giới hạn concurrency (`554, 8554, 80, 8080, 8000, 8899, 443, 37777, 34567`) + tra MAC OUI (`ouiVendors`) + banner grab + bảng `brandProfiles` (20+ hãng camera → RTSP Main/Sub path).<br>- `HandleONVIFEventStream`: đọc sự kiện ONVIF với exponential backoff (`1s..5m`), lọc `PropertyChanged/PropertyUnknown` + `StateActive`, kèm `sanitiseTopic` chống log injection. | - Mô hình 1 container/camera nặng nề, phụ thuộc MongoDB/Cloud hub. SWatch chuyển ngữ toàn bộ logic Discovery 3 tầng + ONVIF Event Stream sang Rust bất đồng bộ chạy gom trong 1 tiến trình duy nhất. |
| **`frigate`** *(Python)* | `frigate/app.py`, `record/maintainer.py`, `ptz/onvif.py`, `storage.py` | - UX/Product chuẩn mực: **Timeline Scrubbing** phân màu theo loại sự kiện, **2-Tier Retention** (giữ video nền ngắn ngày, giữ clip sự kiện dài ngày), **Detection Zones & Motion Masks** dạng đa giác chuẩn hóa `0.0..1.0`, **ONVIF PTZ + Autotrack**. | - Spawn hàng loạt `ffmpeg` / `ffprobe` (`MAX_CONCURRENT_SEGMENT_PROBES = 4` vì probe đồng loạt làm nghẽn CPU).<br>- Decode toàn bộ luồng video sang raw YUV trong shared memory Python để chạy motion/AI → ngốn 300 MB – 1.5 GB RAM, quá tải trên Core 2 Duo / Celeron / Pi cũ. |
| **`ShinobiSource`** *(Node.js)* | `package.json`, `libs/scanners.js`, `libs/onvifDeviceManager.js` | - Hàm `isProbeUrlSafe` chống **SSRF** khi probe URL camera (cho phép LAN `10/8, 172.16/12, 192.168/16`, chặn `0.0.0.0/8`, `169.254.0.0/16`, `fe80::/10`, `fc00::/7`, host số nguyên/hex).<br>- Mô hình phân quyền API Key & user chi tiết tới từng camera (`getMonitorsPermitted`). | - God-files khổng lồ (`webServerPaths.js` 102 KB, `socketio.js` 60 KB), kiến trúc Node.js + spawn `ffmpeg`/`pam-diff` ngốn RAM và khó bảo trì. |

### 1.2. Thành phần Tái sử dụng Trực tiếp từ `spanel-core` (`/home/ubuntu/rust/spanel/spanel-core`)

SWatch kế thừa trực tiếp bộ khung đã kiểm chứng thực tế của SPanel để rút ngắn 50% thời gian phát triển hạ tầng:
- **Build & Runtime Core (`Cargo.toml`, `Makefile`):** Rust 2024 Edition, `mimalloc` global allocator, `tokio`, `axum 0.8` + `tower-http`, `rusqlite 0.32` (`features = ["bundled"]`), `rust-embed 8`, `rustls 0.23` + `hyper-rustls 0.27` (`ring`), `[profile.release]` (`opt-level = "s"`, `lto = "thin"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`), và pipeline `cargo-zigbuild` (`gnu.2.31`).
- **Events & Adaptive Concurrency (`src/events/`):** `EventBus` (`event_bus.rs` dùng `tokio::sync::broadcast`) và `WorkerPool` thích ứng theo số core (`task_manager.rs` giới hạn tác vụ nền nặng theo `max(1, num_cpus / 2)`).
- **Extensions & Utilities (`src/extensions/`, `src/utils/`):**
  - `utils/s3_sigv4.rs` + `extensions/s3_storage.rs` (`S3CompatibleStorage` với 8 MiB rolling multipart stream và `MultipartAbortGuard`) → Tái sử dụng trực tiếp cho **Offsite Cloud Evidence Plugin** (đồng bộ clip/snapshot lên Cloudflare R2 / AWS S3 / MinIO).
  - `extensions/telegram_notifier.rs`, `webhook_channel.rs`, `notification_dispatcher.rs` → Mở rộng hỗ trợ gửi đính kèm ảnh snapshot JPEG và clip MP4 ngắn.
  - `utils/crypto_helper.rs` (`Argon2id` giới hạn `Semaphore(2)` + `AES-256-GCM` + JWT), `api_response.rs`, `http_client.rs`, `path_validator.rs`, `command_runner.rs`, `time_formatter.rs`.
- **Frontend Stack (`web/`):** `Preact 10.25 + @preact/signals 2.0 + Tailwind CSS v4 + Vite 6 + uPlot`, chuẩn ES Module `"type": "module"`, quy tắc **1-1-1**, song ngữ `VI/EN`, Light/Dark mode, 0 tràn ngang trên mobile.

---

## 2. ĐÁNH GIÁ KHẢ THI: 100% PURE RUST VS LAI 80/20 (DECISION MATRIX)

**Kết luận kiến trúc:** Core của SWatch đạt **> 90% là 100% Pure Rust** (chạy độc lập hoàn toàn từ **1 file binary duy nhất + Embedded Web SPA**, 0 cần Python/Node/Docker/FFmpeg để ghi hình, xem lại, Live View MSE/HLS và ONVIF). Phần **Lai 80/20 (<= 10–20%)** được tách ranh giới rạch ròi thành **Optional External Sidecar / External Plugin** cho các bài toán nặng C++ AI runtime hoặc giao thức camera độc quyền đóng.

| Mảng Kỹ thuật | Quyết định | Giải pháp Triển khai | Lý do Kỹ thuật & Kiểm soát Rủi ro |
| :--- | :---: | :--- | :--- |
| **RTSP/RTP/RTCP Ingest & Re-stream 1-ra-N** | **100% Pure Rust** *(+ Optional Per-Camera Fallback)* | Dùng **`retina`** làm ingest engine chính (H.264, H.265, AAC, G.711, Opus, ONVIF Metadata). Hỗ trợ cấu hình `ingest_engine` riêng từng camera (`retina` \| `ffmpeg_fallback` \| `go2rtc`) chỉ khi gặp camera dùng giao thức đóng phi-RTSP (DVRIP 34567, Tapo Cloud, HomeKit, RTMP). | `retina` không phụ thuộc C/FFmpeg, xử lý tốt camera giá rẻ sai timestamp. Tách fallback theo từng camera ra ngoài giúp Core binary giữ thuần Rust và cross-compile sạch 100%. |
| **ONVIF Discovery, Auth, Time Sync, PTZ & Events** | **100% Pure Rust** | Tự viết bằng `tokio::net::UdpSocket` (Multicast `239.255.255.250:3702`) + SOAP XML builder + WS-UsernameToken Digest (`sha1`/`base64`) + `quick-xml` + `hyper-rustls`. Hỗ trợ sẵn `SetSystemDateAndTime` đồng bộ giờ xuống camera. | Tránh các crate WSDL codegen cồng kềnh; tự viết theo mẫu `go2rtc` & `kerberos-agent` kiểm soát triệt để quirk XML của Hikvision, Dahua, Reolink, Tapo, Yoosee. |
| **Storage Engine & Power-Loss-Safe Muxing** | **100% Pure Rust** | Tự triển khai **Micro-fMP4 Rolling Writer + On-demand Virtual MP4 Splicer** bằng Pure Rust (`bytes` + `byteorder`) kết hợp SQLite WAL. | ISO BMFF boxes (`ftyp`, `moov`, `mvex`, `moof`, `mdat`, `mfra`) là cấu trúc nhị phân tĩnh dễ kiểm soát 100%, không phụ thuộc `libffmpeg`, tốc độ ghi I/O tối đa. |
| **Live View: MSE (fMP4 over WS) & LL-HLS** | **100% Pure Rust** | Đẩy thẳng fragment `moof + mdat` qua `axum` WebSocket tới HTML5 MSE (`<video>`), kèm LL-HLS cho iOS Safari cũ & JPEG Snapshot. **Tách audio G.711 (PCMU/PCMA):** Vì MSE không hỗ trợ G.711 trong fMP4, chỉ mux chung audio vào fMP4 nếu là `AAC`/`Opus`; với `G.711`, chỉ mux Video vào fMP4 (chống đen màn hình) và phát audio qua kênh WebAudio PCM riêng. **H.265 Check:** Frontend kiểm tra `MediaSource.isTypeSupported()` để tự fallback sang Sub-stream H.264 / Snapshot khi trình duyệt không hỗ trợ HEVC. | Độ trễ thấp (**0.3s – 0.8s**), **0% CPU transcode**, tương thích tuyệt đối với hàng loạt camera giá rẻ xuất audio G.711 và trình duyệt không có bộ giải mã HEVC phần cứng. |
| **Live View: WebRTC/WHEP & Two-Way Audio** | **Proxy `go2rtc` tùy chọn** *(+ Backchannel G.711)* | Dùng **`whep_go2rtc_proxy.rs`** chuyển tiếp SDP WHEP chuẩn qua sidecar `go2rtc` khi người dùng bật plugin (trả `503 Service Unavailable` rõ ràng khi tắt) và đàm thoại 2 chiều chuẩn RTSP/ONVIF (`G.711 PCMU/PCMA`). | Loại bỏ hoàn toàn nhánh `str0m` chưa mã hóa (`direct-experimental`), đảm bảo an toàn truyền tải và tránh kéo dependency WebRTC nặng vào Core binary. |
| **Motion Detection Siêu Nhẹ & Thumbnail** | **100% Pure Rust** | Ưu tiên theo tầng:<br>1. **ONVIF PullPoint / Metadata Events (~0% CPU)**.<br>2. **Bitstream Keyframe / Bitrate Spike Heuristic (< 0.5% CPU)**.<br>3. **Sub-stream Snapshot / Keyframe Luma Grid Diff (1–2 FPS, < 3% CPU):** Giải mã JPEG (`zune-jpeg`) từ `SnapshotUri` hoặc giải mã chỉ 1 I-frame/giây của Sub-stream bằng `openh264` (tùy chọn feature/CLI fallback) để so lưới điểm ảnh trong vùng đa giác. | Tuyệt đối không giải mã 15–30 FPS liên tục trên máy cũ Core 2 Duo / Pi. Chỉ xử lý I-frame 1 FPS của Sub-stream hoặc JPEG snapshot giữ CPU luôn ở mức vài phần trăm. |
| **Local AI / Vision AI** | **Lai 80/20 (External Plugin Protocol)** | Giao tiếp qua HTTP/Unix Socket với **`CodeProject.AI`** (ưu tiên hàng đầu), **`swatch-ai-plugin`** (tiến trình rời chạy ONNX/TFLite/OpenVINO/Coral có giới hạn CPU/FPS), hoặc Vision API ngoài. | Tránh nhúng thư viện C++ (OpenCV, ONNXRuntime, PyTorch) nặng 50–300 MB vào Core binary, bảo vệ tính ổn định và khả năng cross-compile đa kiến trúc. |
| **Cross-Compile Đa Kiến trúc** | **100% `cargo-zigbuild` (`gnu.2.31`)** | Build chuẩn cho `x86_64-unknown-linux-gnu.2.31`, `aarch64-unknown-linux-gnu.2.31` và mở rộng `armv7-unknown-linux-gnueabihf.2.31` (Raspberry Pi 2/3 32-bit). | Không có C linker phức tạp từ OpenSSL/FFmpeg; chỉ cần chú ý dùng `portable-atomic` cho các bộ đếm `u64` trên target 32-bit `armv7`. |

---

## 3. MA TRẬN PHÂN ĐỊNH TÍNH NĂNG & KIẾN TRÚC TỐI ƯU TỰ NHIÊN (NO UX COMPROMISE)

### 3.1. Nguyên tắc Tối ưu Tự nhiên & Thích ứng Phần cứng (Adaptive Hardware Scaling)

SWatch **không đặt ra các con số ép trần dung lượng bundle hay MB RAM cứng** làm lý do cắt giảm tính năng, thẩm mỹ UI, độ mượt Timeline hay hỗ trợ camera 2K/4K. Hiệu năng vượt trội trên máy cũ đạt được tự nhiên từ thiết kế:

| Thành phần Kiến trúc | Máy Yếu / Laptop Cũ *(1–2 Core, RAM hạn chế, HDD)* | Máy Mạnh *(4+ Core, Nhiều RAM, SSD/AI)* | Cơ chế Vận hành & Thích ứng Tự nhiên |
| :--- | :--- | :--- | :--- |
| **Media Recording Pipeline** | **0% CPU transcode** (Passthrough gốc), tắt decode phụ khi không cần. | **0% CPU transcode** (Passthrough gốc), mở rộng decode snapshot/motion song song. | Mở duy nhất 1 kết nối RTSP/stream (`Single-Ingest 1-ra-N`), ghi thẳng bitstreams xuống Micro-fMP4. |
| **Pre-record RAM Ring Buffer** | Mặc định **5–10 giây** (hoặc tối thiểu **2 GOP hoàn chỉnh**), có ngưỡng bảo vệ mềm tự thu hẹp nếu `% RAM trống` xuống thấp. | Mở rộng linh hoạt (VD: **10–30 giây**) theo cấu hình người dùng & `% RAM trống thực tế`. | **Tính theo thời lượng & GOP** (để hỗ trợ mượt cả camera 2K/4K bitrate cao), thay vì ép cứng dung lượng MB theo từng camera; cho phép chỉnh trong Settings. |
| **Streaming I/O & WorkerPool** | Giới hạn tối đa **1 tác vụ nền nặng** cùng lúc (`max(1, num_cpus / 2)`), hàng đợi FIFO. | Tự động mở rộng đa luồng song song (`num_cpus / 2`) cho Export/S3 Upload/Probe. | Toàn bộ Playback/Export/Backup dùng **Async Streaming I/O** (`AsyncRead`/`AsyncWrite`), không bao giờ nạp trọn file video vào RAM. |
| **Memory Allocator & Web UI** | `mimalloc` trả RAM ngay về OS + **Lazy-load chunk** cho các trang/editor nặng. | Tương tự + giữ UI mượt 60fps với đa luồng Web Worker cho Canvas Timeline. | Nhúng SPA qua `rust-embed` (nén sẵn `.br`/`.gz`), tải lười các thành phần nặng (Zone Editor, Timeline nâng cao) mà không cắt xén trải nghiệm. |

### 3.2. Ma trận Phân định Tính năng

| Nhóm Tính năng | Phân loại | Thiết kế Cụ thể trong SWatch |
| :--- | :---: | :--- |
| **ONVIF 3 Tầng + Time Sync (`SetSystemDateAndTime`)** | **CORE BẮT BUỘC** | Quét LAN đa phương thức (bao gồm port `2020` Tapo & `5000` Yoosee), thẩm vấn Profile Main/Sub, lấy Snapshot URI, đồng bộ giờ UTC xuống camera định kỳ/sau reconnect, fallback 25+ chữ ký RTSP theo hãng. |
| **RTSP Single-Ingest 1-ra-N & Power-Loss-Safe Recording** | **CORE BẮT BUỘC** | 1 kết nối RTSP/stream (`retina`, tùy chọn `ingest_engine` fallback) phân phối cho Ghi hình + Live View + Plugin; ghi Micro-fMP4 chịu cúp điện (tự tách segment ngay khi đổi SPS/PPS/độ phân giải); Startup Crash Recovery. |
| **Dual-Stream, Lịch ghi hình, Multi-Disk, OS Disk Safety Floor & Pin** | **CORE BẮT BUỘC** | Main ghi / Sub xem lưới; lịch ghi theo thứ/giờ (`record_schedule_json`); gộp nhiều ổ đĩa cũ + sàn an toàn ổ OS (**OS Disk Safety Floor** luôn chừa trống 5–10% hoặc ngưỡng GB); khóa vĩnh viễn clip quan trọng (`is_pinned`). |
| **Dashboard SPA, Kiosk/TV Wall, Live MSE/LL-HLS, Timeline & Export** | **CORE BẮT BUỘC** | Preact + Signals + Tailwind v4 nhúng trong binary; đa bố cục + **Chế độ Kiosk/TV Wall** (toàn màn hình, auto-reconnect, lưu bố cục theo thiết bị); MSE xử lý an toàn audio G.711 & fallback H.265; Timeline Scrubbing đa cam; Export nối fragment `moof+mdat` hoặc Standard MP4; link chia sẻ tạm. |
| **Backup & Restore Cấu hình 1 chạm** | **CORE BẮT BUỘC** | Xuất/nhập trọn bộ cấu hình (cameras, zones, schedules, alert rules, volumes, plugins, settings — trừ video) trong 1 file để phục hồi nhanh khi đổi máy. |
| **Chế độ Nhà/Ra ngoài (`Home/Away/Night`), Snooze, Zones & PTZ** | **CORE BẮT BUỘC** | Chuyển nhanh profile cảnh báo + nút **Snooze 1 chạm** (Dashboard & MQTT); đa giác Detection Zones & Privacy Masks chuẩn hóa `0..1`; điều khiển ONVIF PTZ & Presets; ONVIF PullPoint Events. |
| **Giám sát Laptop Power/AC, S.M.A.R.T & Signal Watchdog** | **CORE BẮT BUỘC** | Đọc `/sys/class/power_supply` (cảnh báo mất điện lưới tức thì + Eco Power-Save Mode trên pin + Emergency Flush ở mức pin yếu), nhiệt độ CPU, S.M.A.R.T ổ cứng cũ & watchdog mất tín hiệu. |
| **Client-Ready API v1, Reverse Proxy (`trusted_proxies`) & Per-Camera RBAC** | **CORE BẮT BUỘC** | JWT + API Key phân quyền tới từng Camera (`view_live`, `view_playback`, `export`, `ptz`, `config`), hỗ trợ `trusted_proxies` (`X-Forwarded-For`/`Proto`) chạy chuẩn sau Nginx, Cloudflare Tunnel, Tailscale. |
| **Adaptive Buffering, Sub-stream Keyframe Luma Motion, Proxy `go2rtc` WHEP** | **THÍCH ỨNG PHẦN CỨNG** | Pre-record theo thời lượng/GOP tự bảo vệ theo `% RAM trống`, điều chỉnh tần suất Luma theo CPU & trạng thái pin AC/Battery. |
| **CodeProject.AI, Local AI Sidecar, Telegram/Zalo/MQTT, S3 Offsite** | **PLUGIN MỞ RỘNG** | Giao tiếp qua `EventBus` & External Plugin Protocol (có Drop-Oldest Backpressure & Circuit Breaker); tái sử dụng `S3CompatibleStorage` từ SPanel để đẩy bằng chứng lên R2/S3; hỗ trợ `go2rtc` sidecar tùy chọn cho camera phi-RTSP. |
| **CPU Video Transcoding, Nhúng C++ AI/OpenCV, `.so` Runtime (`libloading`), DB ngoài (MySQL/MongoDB)** | **LOẠI BỎ KHỎI CORE** | Tuyệt đối cấm decode/re-encode liên tục trên CPU trong Core; cấm nhúng thư viện C++ AI nặng hoặc dynamic `.so` phá hỏng single-binary cross-compile. |

---

## 4. KIẾN TRÚC MEDIA ENGINE, STORAGE ENGINE & ONVIF DISCOVERY

### 4.1. RTSP Single-Ingest & Re-stream Engine (1-ra-N) + Xử lý Camera Giá rẻ
Mỗi stream của camera chỉ mở **duy nhất 1 phiên RTSP** qua `CameraIngestWorker` (mặc định dùng `retina::client::Session`; cho phép cấu hình `ingest_engine = ffmpeg_fallback | go2rtc` riêng từng camera nếu là camera dị biệt) và phát tán `Arc<MediaPacket>` (`bytes::Bytes` zero-copy, `pts_90k`, `dts_90k`, `wall_clock_ms`, `is_keyframe`, `track_id`) tới 4 đích đồng thời:
1. **`PreRecordRingBuffer`:** Bộ đệm vòng trong RAM **tính theo thời lượng & GOP** (mặc định `5–10 giây` hoặc tối thiểu **2 GOP hoàn chỉnh** — bắt đầu từ Keyframe, hỗ trợ mượt cả cam 2K/4K bitrate cao), kèm **ngưỡng bảo vệ mềm tự động tính theo `% RAM trống thực tế của máy`** (cho phép người dùng chỉnh trong Settings) để bảo vệ máy RAM thấp khỏi OOM.
2. **`StorageSegmentWriter`:** Nhận packet (Video + Audio gốc) và flush từng GOP xuống ổ đĩa theo chuẩn Micro-fMP4.
3. **`LiveStreamBroadcaster` (`tokio::sync::broadcast`):** Cấp phát cho N client Live View đồng thời. Ngay khi client mới kết nối, hệ thống bơm ngay `InitSegment (ftyp+moov)` + **GOP gần nhất trong `PreRecordRingBuffer`** → hình ảnh hiển thị tức thì, không phải chờ Keyframe tiếp theo.
   - **Rào chắn Tương thích Audio G.711 (PCMU/PCMA) trên MSE:** HTML5 MSE **không hỗ trợ G.711 trong fMP4**. Khi stream lên trình duyệt, chỉ mux chung track Audio vào fMP4 nếu codec là **`AAC` hoặc `Opus`**; nếu là `G.711`, `MseLiveMuxer` chỉ mux **Video-only vào fMP4** (tránh lỗi đen màn hình `SourceBuffer`) và tách gói G.711 qua kênh phụ để trình duyệt tự chọn bật tiếng bằng WebAudio PCM nhẹ. (Trên đĩa vẫn ghi đầy đủ Audio gốc).
   - **Rào chắn Video H.265 (HEVC):** Frontend kiểm tra `MediaSource.isTypeSupported()` trước khi phát; nếu trình duyệt không hỗ trợ HEVC, tự động chuyển sang Sub-stream H.264 hoặc Snapshot kèm thông báo rõ ràng.
4. **`DetectionTap`:** Chuyển tiếp I-frame của Sub-stream hoặc điều phối lấy JPEG snapshot cho Motion/AI Plugin.

**Chống treo & sửa lỗi camera IP giá rẻ:**
- Tự động thương lượng `TCP Interleaved` trước, fallback sang `UDP` nếu camera từ chối TCP.
- Bật xử lý sai lệch timestamp của `retina` (RTP timestamp nhảy lùi, thiếu RTCP Sender Report), tự chèn `PixelAspectRatio` chuẩn cho sub-stream anamorphic (học từ `moonfire-nvr/server/src/stream.rs`).
- **Reconnect Exponential Backoff + `SessionGroup`:** Thử lại theo chu kỳ `1s → 2s → 4s → 8s → 15s → 30s` (kèm jitter), dùng `retina::client::SessionGroup` đợi phiên cũ `TEARDOWN` xong mới mở phiên mới để không làm tràn bảng kết nối (giới hạn 2–4 session) trên chip camera giá rẻ.
- **Stale Stream Watchdog:** Nếu quá `15s` không có gói RTP mới dù TCP chưa đóng (hiện tượng treo ngầm trên camera Wi-Fi), chủ động ngắt phiên, phát `CameraEvent::SignalLost` và khởi tạo lại kết nối.

### 4.2. Định dạng Lưu trữ Chống Mất Điện (Power-Loss-Safe Storage Engine)

| Tiêu chí So sánh | Standard MP4 truyền thống | Raw Sample + SQLite `video_index` *(Moonfire NVR)* | **Hybrid Micro-fMP4 Rolling File + SQLite WAL *(Chốt cho SWatch)*** |
| :--- | :--- | :--- | :--- |
| **Khi cúp điện đột ngột không UPS** | Hộp `moov` nằm cuối chưa được ghi → **Hỏng 100% toàn bộ file** | An toàn các file đã đóng; file đang ghi (tới 60s) bị bỏ qua hoàn toàn | **An toàn từng GOP 2–4s:** File đã có `ftyp+moov` ở đầu; mỗi GOP flush 1 khối `moof+mdat` độc lập → **chỉ mất tối đa 1–3s cuối**, phần trước vẫn phát hoàn hảo! |
| **Tự đọc được không cần DB?** | Có (nếu đã đóng file) | Không (chỉ là raw `mdat`, bắt buộc phải có DB để dựng header) | **Có 100%:** Đúng chuẩn ISO BMFF Fragmented MP4, rút ổ đĩa cắm sang máy khác mở trực tiếp bằng VLC/FFmpeg ngay lập tức. |
| **Hỗ trợ Audio (AAC/Opus/G.711)** | Có | Chưa có sẵn trong schema chính | **Lưu đầy đủ audio gốc trên đĩa** (tự động tách G.711 khỏi fMP4 khi stream MSE lên trình duyệt). |
| **Số file & Áp lực I/O trên HDD cũ** | Ít file (1 file/phút) | Ít file (1 file/phút), seek tối ưu | **Ít file (1 file `.mp4`/phút, Staggered Rotation lệch pha)** + `gop_index_blob` (~240 B/phút) trong SQLite WAL để seek tới từng GOP chỉ trong < 10ms. |

- **Đóng/Mở Segment tức thì khi đổi tham số Codec (`SPS/PPS/VPS` Change):** Nếu camera thay đổi độ phân giải, FPS hoặc tham số `SPS/PPS/VPS` giữa chừng (VD: chuyển chế độ ngày/đêm hoặc đổi cấu hình luồng), `StorageSegmentWriter` **bắt buộc đóng ngay segment Micro-fMP4 hiện tại** (`finalize_segment`) và mở segment mới với hộp `ftyp + moov` cập nhật, tuyệt đối không ghi chung hai cấu hình codec khác nhau vào cùng một file.
- **Cơ chế Crash Recovery (`StartupOrphanRecoverer`):** Khi khởi động lại sau sự cố mất điện, SWatch kiểm tra các dòng `status = 'in_progress'` trong `recording_segments`, đọc tuần tự hộp `moof + mdat` từ đầu file `.mp4` tương ứng, dùng `ftruncate()` cắt bỏ phần byte ghi dở của fragment cuối cùng bị đứt quãng, tính lại `duration_ms` & `gop_index_blob`, rồi cập nhật `status = 'recovered'`. Toàn bộ video đến sát thời điểm cúp điện (trừ 1–3s trên RAM) được bảo toàn nguyên vẹn.
- **Thuật toán Playback & Export (`start..end`) On-the-Fly:**
  - **Playback & Export Streaming (Ưu tiên nối fragment `moof+mdat`):** Đọc `gop_index_blob` để xác định byte offset của GOP chứa `T_start`, `pread` trực tiếp các khối `moof + mdat` gửi ra HTTP/MSE (chỉ cập nhật liên tục `mfhd` sequence number và `tfdt` decode timestamp để nối mượt nhiều segment mà không cần xây lại toàn bộ cây `moov`). Với track `G.711`, chỉ đẩy Video track vào fMP4 MSE và stream audio riêng qua WebAudio.
  - **Tùy chọn Standard Unfragmented MP4 Export:** Giữ bộ `VirtualMp4Splicer` (dựng `ftyp + moov` chuẩn với `stts`, `stsz`, `stss`, `co64` theo kỹ thuật của `moonfire-nvr/server/src/mp4.rs`) làm tùy chọn cho clip ngắn tải về hoặc gửi qua Telegram/Zalo/Mobile để đảm bảo tương thích 100% trên mọi ứng dụng nhắn tin và trình phát di động (vẫn chạy qua Async Streaming I/O, **0% CPU transcode**, **0 byte file tạm**).

### 4.3. Multi-Disk Storage Pool, OS Disk Safety Floor, 2-Tier Retention & Pin/Lock
- Quản lý nhiều ổ đĩa/mount point cũ (`storage_volumes`) với tệp đánh dấu `.swatch_volume_meta` (`volume_uuid` + `db_uuid` học từ `DirMeta` của Moonfire NVR) nhằm ngăn ghi nhầm vào phân vùng `/` khi ổ USB/HDD rời bị ngắt kết nối.
- **OS Disk Safety Floor (Sàn An toàn Ổ đĩa Hệ điều hành):** Mỗi volume (đặc biệt là volume nằm chung phân vùng với `/`) bắt buộc thiết lập sàn trống tối thiểu (`min_free_percent` mặc định **5–10%** hoặc `reserved_free_bytes` theo GB cấu hình được). Ngay khi dung lượng trống chạm sàn: `StoragePruner` lập tức ép xóa các segment cũ nhất không gắn cờ `is_pinned`; nếu toàn bộ đều được khóa hoặc không đủ chỗ giải phóng, hệ thống **tạm dừng ghi hình trên volume đó và phát cảnh báo khẩn cấp**, tuyệt đối không để đầy 100% làm treo OS/SQLite.
- **2-Tier Retention + Pin/Lock:** Phân biệt thời gian giữ video nền liên tục (`retention_continuous_days`) và video có sự kiện (`retention_event_days`); các segment/event được gắn cờ `is_pinned = 1` được miễn trừ tuyệt đối khỏi bộ dọn dẹp FIFO thông thường.

### 4.4. Quy trình Tự động Dò Camera 3 Tầng (Zero-Friction Onboarding) & Đồng bộ Giờ ONVIF
1. **Tầng 1 — Quét LAN Đa Phương Thức (Không cần mật khẩu):**
   - Bắn gói UDP Multicast **ONVIF WS-Discovery** (`239.255.255.250:3702`, `tds:NetworkVideoTransmitter`).
   - Quét có kiểm soát (`Semaphore(64)`) các cổng camera phổ biến gồm **`554, 8554, 80, 8080, 8000, 8899, 2020` (TP-Link Tapo), `5000` (Yoosee / camera nội địa), `443, 37777, 34567`** trên subnet cục bộ hoặc IP người dùng nhập (bảo vệ bằng bộ lọc chống **SSRF** `is_probe_ip_safe` chỉ chặn loopback/link-local `169.254/16`/`0.0.0.0/8` mà cho phép dải LAN `10/8`, `172.16/12`, `192.168/16`), kết hợp đọc `/proc/net/arp` tra **MAC OUI** và lấy RTSP `OPTIONS` / HTTP Server Banner.
2. **Tầng 2 — Thẩm vấn ONVIF Tự động & Đồng bộ Giờ (Sau khi nhập `username`/`password`):**
   - Gọi chuỗi SOAP (`WS-UsernameToken PasswordDigest` + HTTP Digest fallback): `GetDeviceInformation` → `GetCapabilities`/`GetServices` → `GetProfiles` (tự tách **Main Stream** độ phân giải cao và **Sub Stream** độ phân giải thấp) → `GetStreamUri` & `GetSnapshotUri` → `GetPTZCapabilities`.
   - **Tự đồng bộ giờ ONVIF (`SetSystemDateAndTime`):** Khi bật `sync_time_onvif`, Core tự động đẩy giờ UTC từ máy chủ xuống camera khi thêm mới, định kỳ hàng ngày và ngay sau khi kết nối lại (khắc phục dứt điểm lỗi camera giá rẻ hỏng/hết pin CMOS bị reset về năm 1970 sau khi mất điện).
   - Hỗ trợ đăng ký `CreatePullPointSubscription` nhận Motion/AI Events trực tiếp từ chip camera *(triển khai ở Giai đoạn 2 cùng Event Timeline)*.
3. **Tầng 3 — Brand RTSP Signature Matrix Fallback & Nhập Thủ công:**
   - Nếu camera tắt/không hỗ trợ ONVIF, tự đối chiếu thương hiệu từ OUI/Banner với bảng **25+ Mẫu Đường dẫn RTSP theo Hãng** (kế thừa `agent/machinery/src/onvif/brands.go`: Hikvision/Ezviz, Dahua/Imou/Amcrest, Reolink, TP-Link/Tapo, Uniview, Axis, Hanwha, Yoosee, Vivotek, Foscam...) và tự động gửi `DESCRIBE` xác thực. Chỉ hiển thị form nhập URL RTSP thủ công nếu cả 3 tầng đều không khớp.

---

## 5. KIẾN TRÚC MODULE, EVENTBUS, EXTERNAL PLUGIN PROTOCOL & CLIENT-READY API

### 5.1. Sơ đồ Kiến trúc Tổng thể SWatch

```mermaid
flowchart TB
    subgraph Clients["Clients (Desktop / Tablet / Mobile / Home Assistant)"]
        WebUI["Embedded Preact SPA (MSE / WHEP / Timeline / Zones)"]
        ExtClients["Mobile / Desktop / TV Clients (REST + OpenAPI + WS)"]
        Hass["Home Assistant (MQTT Auto-Discovery)"]
    end

    subgraph SWatchCore["SWatch Single Binary (Pure Rust Core + Embedded Web UI)"]
        direction TB
        subgraph ApiSecurity["API Gateway & Security (Axum + Rustls)"]
            ProxyGuard["Trusted Proxies (X-Forwarded-For / Proto)"]
            AuthRBAC["JWT + API Key + Per-Camera RBAC Guard"]
            ShareGate["Temporary Share-Link Token Verifier"]
            RestWs["REST API (/api/v1/*) + OpenAPI + WS Hub"]
        end

        subgraph MediaPipeline["Media & Discovery Engine"]
            Onvif3Tier["ONVIF 3-Tier Discovery (2020/5000) + Time Sync + PTZ + Events"]
            IngestWorker["CameraIngestWorker (retina + Fallback Engine)"]
            MediaHub["MediaHub 1-ra-N (GOP Pre-Record Buffer + Broadcaster)"]
            LiveStreamer["Live Streamer (MSE Video/G.711 PCM / WHEP / LL-HLS)"]
        end

        subgraph StorageEngine["Power-Loss-Safe Storage & Playback"]
            MicroWriter["Micro-fMP4 Segment Writer (SPS/PPS Split + GOP Flush)"]
            CrashRec["Startup Crash Recovery + OS Disk Safety Floor"]
            Mp4Splicer["Fragment & Virtual MP4 Splicer (Playback + Export)"]
            BatchDb["DbBatchWriter + SQLite WAL (swatch.db)"]
        end

        subgraph SystemPlugins["EventBus, Hardware Watchdog & Plugin Bridge"]
            EventBus["Typed Async EventBus (tokio::sync::broadcast)"]
            HwWatchdog["Laptop Power/AC (/sys/class/power_supply) & S.M.A.R.T Guard"]
            PluginMgr["ExternalPluginManager (Drop-Oldest Queue + Circuit Breaker)"]
        end
    end

    subgraph ExternalEcosystem["Optional External Plugins & Cloud (Lai 80/20)"]
        CpAI["CodeProject.AI / Local AI Sidecar (HTTP / Unix Socket)"]
        Notifiers["Telegram / Zalo (Bot & OA) / Discord / Webhook / MQTT"]
        CloudS3["Offsite Cloud Evidence (S3CompatibleStorage -> R2 / S3)"]
        Go2RtcOpt["Optional go2rtc Sidecar (Tapo / Tuya / DVRIP)"]
    end

    WebUI <-->|"HTTPS / WSS / WHEP"| ApiSecurity
    ExtClients <-->|"HTTPS / WSS"| ApiSecurity
    Hass <-->|"MQTT"| Notifiers
    ApiSecurity --> MediaPipeline
    ApiSecurity --> StorageEngine
    Onvif3Tier -->|"Auto-config & Camera Events"| IngestWorker
    IngestWorker --> MediaHub
    MediaHub --> LiveStreamer
    MediaHub --> MicroWriter
    MicroWriter --> CrashRec
    Mp4Splicer --> BatchDb
    MediaHub -->|"Sub-stream / Snapshot (Drop-Oldest)"| PluginMgr
    EventBus --> PluginMgr
    HwWatchdog -->|"AC Power Lost / Low Battery / SMART Warn"| EventBus
    PluginMgr <-->|"Timeout 2s + Circuit Breaker"| CpAI
    PluginMgr --> Notifiers
    PluginMgr -->|"Clip & Snapshot Sync"| CloudS3
    Go2RtcOpt -.->|"RTSP Bridge (Optional)"| IngestWorker
```

### 5.2. Định nghĩa Các Trait Lõi (`src/extensions/`)

```rust
#[async_trait]
pub trait CameraIngestSource: Send + Sync {
    async fn connect(&mut self) -> Result<StreamCodecInfo, AppError>;
    async fn next_packet(&mut self) -> Result<Option<Arc<MediaPacket>>, AppError>;
    async fn send_backchannel_audio(&self, pcm_or_g711: Bytes) -> Result<(), AppError>;
}

#[async_trait]
pub trait StorageVolumeProvider: Send + Sync {
    async fn append_fragment(&mut self, frag: &EncodedFragment) -> Result<FragmentLocation, AppError>;
    async fn finalize_segment(&mut self, meta: SegmentFinalizeMeta) -> Result<(), AppError>;
    async fn recover_orphan(&self, path: &Path) -> Result<Option<RecoveredSegment>, AppError>;
    async fn open_byte_range(&self, path: &Path, offset: u64, len: u64) -> Result<BoxedByteStream, AppError>;
    async fn delete_segment_file(&self, path: &Path) -> Result<(), AppError>;
}

#[async_trait]
pub trait EventDetectorPlugin: Send + Sync {
    fn plugin_id(&self) -> &str;
    async fn detect_frame(&self, req: FrameDetectionRequest) -> Result<Vec<DetectedObject>, AppError>;
    async fn health_check(&self) -> Result<PluginHealth, AppError>;
}

#[async_trait]
pub trait NotificationChannel: Send + Sync {
    fn channel_type(&self) -> &str;
    async fn send_event_alert(&self, alert: &DispatchAlertPayload) -> Result<(), AppError>;
}

#[async_trait]
pub trait OffsiteEvidenceUploader: Send + Sync {
    async fn upload_evidence(&self, key: &str, reader: BoxedAsyncRead, size_hint: u64) -> Result<String, AppError>;
}
```

### 5.3. Giao thức External Plugin API & Cách ly Lỗi (Backpressure + Circuit Breaker)
- **Nguyên tắc tối thượng — Ghi hình không bao giờ bị chặn:** Mỗi AI plugin kết nối qua hàng đợi **`Drop-Oldest` dung lượng 1 (`watch`/`mpsc(1)`)**, khóa trần `max_fps` (mặc định 1–2 FPS chỉ khi có Motion/ONVIF trigger) và `timeout_ms` (mặc định 2.000ms). Nếu plugin treo hoặc quá tải, frame mới ghi đè frame cũ trong slot chờ; nếu lỗi liên tiếp 5 lần, **Circuit Breaker** ngắt kết nối plugin trong `30s` trước khi thử lại.
- **`CodeProject.AI` Adapter:** Gửi ảnh JPEG cắt/nén nhẹ qua `POST /v1/vision/detection` (`multipart/form-data`: `image`, `min_confidence`), đối chiếu tâm đáy bounding box (`bottom-center`) với đa giác **`DetectionZone`** của camera trước khi ghi nhận `ai_object` event.
- **`Zalo` Notification Architecture:** Hỗ trợ 3 chế độ cấu hình linh hoạt qua `notification_channels`: (1) **Zalo Bot API / Webhook Bridge**, (2) **Zalo OA API v3** (`openapi.zalo.me/v3.0/oa/message/cs` đính kèm ảnh/cảnh báo), và (3) **Self-hosted Zalo Bridge Sidecar** (nhận payload JSON chuẩn + snapshot/clip hoặc share URL tạm).
- **`Telegram` Notification Adapter:** Gửi tức thời `sendPhoto` (snapshot + tên camera + nhãn AI + link xem nhanh), sau đó gửi bổ sung `sendVideo` (clip MP4 5–10s cắt không transcode) khi sự kiện kết thúc.
- **`Offsite Cloud Evidence Plugin`:** Tái sử dụng nguyên vẹn `S3CompatibleStorage` (`utils/s3_sigv4.rs`) từ `spanel-core` để chỉ đồng bộ ảnh snapshot + clip sự kiện quan trọng lên Cloudflare R2 / AWS S3 / Backblaze B2 (chống mất bằng chứng khi máy chủ tại hiện trường bị trộm/phá).

### 5.4. Tiện ích Đặc thù Máy cũ & Laptop Hỏng màn (`HardwareWatchdog`)
- **Laptop Power / Built-in UPS Monitor (`/sys/class/power_supply/`):** Đọc trực tiếp `AC*/online`, `BAT*/capacity`, `BAT*/status` mỗi 3 giây (0 subprocess).
  - Khi `AC online: 1 → 0`: Phát tức thì cảnh báo mất điện lưới (`PowerEvent::AcPowerLost`) qua Telegram/Zalo/MQTT, đẩy gấp các clip sự kiện đang chờ lên Cloud S3/R2, và tự kích hoạt **Eco Power-Save Mode** (tạm dừng AI/Motion phần mềm nặng, ưu tiên giữ ghi hình passthrough và ONVIF events).
  - Khi pin xuống dưới ngưỡng nguy hiểm (`< 10%`): Flush toàn bộ fragment đang mở, chạy `PRAGMA wal_checkpoint(TRUNCATE)` và thông báo trạng thái cuối trước khi hết pin.
- **Disk S.M.A.R.T & Thermal Watchdog:** Đọc `/sys/class/thermal/thermal_zone*/temp`, `/sys/block/*/stat` và gọi định kỳ `smartctl -j -a` (nếu có) qua `command_runner` để cảnh báo sớm lỗi `Reallocated_Sector_Ct`, `Current_Pending_Sector`, quá nhiệt HDD (> 55°C) hoặc độ trễ `fsync` tăng bất thường.

### 5.5. Chuẩn REST API v1, Reverse Proxy & WebSocket Client-Ready (`/api/v1/*`, kèm OpenAPI `/api/v1/openapi.json`)

- **Hỗ trợ Reverse Proxy (`trusted_proxies`):** Bổ sung cấu hình `trusted_proxies` (CIDR/IP đáng tin cậy như `127.0.0.1`, `10.0.0.0/8`, `100.64.0.0/10` Tailscale) để Middleware phân giải đúng `X-Forwarded-For` và `X-Forwarded-Proto`, đảm bảo `wss://`, Rate Limiter theo IP thực, Audit Log và Share URL hoạt động chuẩn sau Nginx Proxy, Cloudflare Tunnel hoặc Tailscale.

| Nhóm API | Endpoints Tiêu biểu | Phân quyền & Ghi chú Kỹ thuật |
| :--- | :--- | :--- |
| **Auth & RBAC** | `POST /api/v1/auth/login`, `/refresh`, `GET/POST /api/v1/users`, `/api-keys`, `/camera-permissions` | JWT + API Key, 4 role (`admin`, `operator`, `viewer`, `api_client`), bảng `camera_permissions` kiểm soát quyền tới từng `camera_id`. |
| **ONVIF & Discovery** | `POST /api/v1/discovery/scan`, `/probe`, `POST /api/v1/cameras/{id}/sync-time`, `/ptz`, `GET/POST /presets` | Quét WS-Discovery + Subnet TCP (`2020`, `5000`...) + Brand RTSP matrix; đồng bộ giờ ONVIF; điều khiển PTZ. |
| **Live Stream** | `WS /api/v1/streams/{id}/mse`, `WS /audio-pcm`, `POST /whep`, `GET /hls/index.m3u8`, `GET /snapshot.jpg`, `WS /backchannel` | MSE fMP4 over WS (tự tách G.711 sang `audio-pcm`), WebRTC WHEP (`whep_go2rtc_proxy`), LL-HLS fallback cho iOS, JPEG snapshot, đàm thoại 2 chiều. |
| **Playback & Export** | `GET /api/v1/recordings/{id}/timeline`, `GET /play.mp4`, `GET /export.mp4?format=fmp4\|mp4`, `POST /segments/{seg}/pin`, `POST /api/v1/shares`, `GET /s/{token}/clip.mp4` | Truy vấn timeline < 1ms qua covering index; `play.mp4` hỗ trợ HTTP Range `206`; `export.mp4` ưu tiên nối `moof+mdat` hoặc Standard MP4; link chia sẻ tạm có mật khẩu/hết hạn. |
| **Alerts Mode & Snooze** | `PUT /api/v1/alerts/mode` (`home` \| `away` \| `night`), `POST /api/v1/alerts/snooze` (`duration_mins`), `GET /api/v1/events` | Chuyển profile cảnh báo & tạm tắt thông báo 1 chạm (đồng bộ Dashboard + MQTT); `CRUD /cameras/{id}/zones`, `/storage/volumes`, `/plugins`, `/notifications`. |
| **Backup & System Health** | `GET /api/v1/system/config-backup`, `POST /api/v1/system/config-restore`, `GET /system/health`, `WS /api/v1/ws/events` | Backup/Restore cấu hình 1 chạm (JSON/archive trừ video); Event & Hardware Metrics (AC/Battery, S.M.A.R.T, Camera status) multiplexed qua WebSocket. |

---

## 6. TECH STACK RUST & FRONTEND + CHIẾN LƯỢC BUILD ĐA KIẾN TRÚC

### 6.1. Bảng Chọn Crate Rust (`Cargo.toml` — Rust 2024 Edition)

| Nhóm | Crates Lựa chọn | Vai trò & Lý do |
| :--- | :--- | :--- |
| **Core Runtime & Web** | `mimalloc`, `tokio`, `axum 0.8` (`ws`, `multipart`), `tower`, `tower-http`, `rust-embed 8`, `mime_guess` | Giữ nguyên stack của `spanel-core` cho footprint nhỏ, tốc độ cao và chống phân mảnh bộ nhớ dài ngày. |
| **DB & Bảo mật** | `rusqlite 0.32` (`bundled`), `argon2`, `aes-gcm`, `jsonwebtoken`, `ring 0.17` (`ed25519`), `hmac`, `sha1`, `sha2`, `rand`, `base64`, `hex` | SQLite WAL nhúng sẵn; Argon2id giới hạn `Semaphore(2)`; AES-256-GCM mã hóa mật khẩu camera & plugin secret; `ring` xác thực chữ ký số `ed25519`; SHA-1 phục vụ ONVIF WS-UsernameToken Digest. |
| **Media & RTSP/Snapshot** | `retina 0.4` (`h265`), `h264-reader 0.9`, `bitstream-io 4.9`, `bytes`, `byteorder`, `zune-jpeg 0.4`, `jpeg-encoder 0.6` | **100% Pure Rust** cho RTSP ingest, đọc SPS/PPS/VPS, đóng gói fMP4/MP4 và giải mã/nén JPEG thumbnail/motion. |
| **ONVIF & Network** | `quick-xml 0.37`, `socket2 0.5`, `hyper 1`, `hyper-util 0.1`, `hyper-rustls 0.27`, `rustls 0.23` (`ring`) | Pure Rust XML/SOAP parser & HTTP/TLS client không phụ thuộc OpenSSL. |
| **System & Utils** | `sysinfo 0.33`, `tokio-cron-scheduler 0.13`, `tokio-util`, `futures-util`, `async-trait`, `serde`, `serde_json`, `thiserror 2`, `tracing`, `uuid`, `portable-atomic` | Giám sát phần cứng, lập lịch dọn dẹp/kiểm tra S.M.A.R.T, và `portable-atomic` bảo đảm an toàn `AtomicU64` khi cross-compile `armv7`. |

### 6.2. Chiến lược Cross-Compile Đa Kiến trúc (`Makefile` + `cargo-zigbuild`)
- Sử dụng `cargo-zigbuild` với `[profile.release]` (`opt-level = "s"`, `lto = "thin"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`) cho 3 target `glibc 2.31+` (tránh `musl` để không xung đột linker với `mimalloc` và `rusqlite bundled`):
  1. `x86_64-unknown-linux-gnu.2.31` (PC/Laptop/Server Intel & AMD cũ/mới)
  2. `aarch64-unknown-linux-gnu.2.31` (Raspberry Pi 3/4/5 64-bit, Orange Pi, ARM64)
  3. `armv7-unknown-linux-gnueabihf.2.31` (Đánh giá khả thi **ĐẠT** nhờ loại bỏ hoàn toàn C++ FFmpeg/OpenSSL/OpenCV; chỉ cần bọc bộ đếm `u64` bằng `portable-atomic` để phục vụ Raspberry Pi 2/3 chạy OS 32-bit và TV Box ARMv7 cũ).

### 6.3. Frontend Tech Stack (`web/` — Preact + Signals + Tailwind CSS v4 + Vite)
Kế thừa chuẩn **ES Module `"type": "module"`**, quy tắc **1-1-1**, song ngữ `VI/EN`, Light/Dark mode từ `spanel-core/web` với các component chuyên biệt cho NVR:
- `MseVideoPlayer.jsx` & `WhepVideoPlayer.jsx`: Tự chọn MSE fMP4 over WS, kiểm tra `MediaSource.isTypeSupported()` cho H.265 (tự động fallback Sub-stream H.264 / Snapshot khi trình duyệt không hỗ trợ HEVC), giải mã audio G.711 riêng qua WebAudio PCM khi cần, bắt kịp live-edge khi tab ngủ, tự chuyển Sub-stream khi xem lưới và Main-stream khi mở Focus/1x1.
- `MultiCamGrid.jsx` & **Kiosk / TV Wall Mode**: Bố cục `1x1`, `2x2`, `3x3`, `4x4`, `1+5 Focus`, tự động co giãn responsive 0 tràn ngang trên mobile; **Chế độ Kiosk / TV Wall** ẩn toàn bộ sidebar/topbar, tự động reconnect mượt khi rớt mạng và lưu bố cục lưới riêng theo từng thiết bị.
- `TimelineScrubber.jsx`: `<canvas>` 60fps cuộn mượt 24h, zoom từ 24h xuống từng giây, hiển thị vạch màu sự kiện (`Continuous`, `Motion`, `ONVIF`, `AI`), chọn đoạn `start..end` để bấm **Cắt & Tải MP4 tức thì** hoặc **Chia sẻ link tạm**.
- `ZonePolygonEditor.jsx`: Vẽ đa giác `Detection Zones` & `Privacy Masks` trên snapshot.
- `PtzJoystickPad.jsx`, `AlertModeSnoozeBar.jsx` & `PowerAndDiskHealthBanner.jsx`: Điều khiển PTZ/Presets, thanh chọn nhanh `Home / Away / Night` + `Snooze` cảnh báo 1 chạm và thanh trạng thái `AC/Battery %`, nhiệt độ CPU, S.M.A.R.T.

### 6.4. Cấu trúc Thư mục Dự án `SWatch` (Chuẩn 1-1-1 & Strict DRY)

```text
swatch/
├── Cargo.toml
├── Makefile                            # cross-x86_64, cross-aarch64, cross-armv7 qua cargo-zigbuild
├── migrations/
│   └── 0001_initial_schema.sql         # 14 bảng SQLite WAL + covering indexes
├── deploy/                             # swatch.service, swatch-apply.path, swatch-apply.service, install.sh
├── src/
│   ├── main.rs                         # Entrypoint + CLI (swatch / sw)
│   ├── app_state.rs                    # AppState (DbPool, DbBatchWriter, EventBus, MediaHubMap, WorkerPool)
│   ├── cli/                            # cli_runner.rs, cli_dispatch.rs, cli_doctor.rs, cli_install.rs, cli_uninstall.rs, cli_repair.rs, install_manifest.rs
│   ├── config/                         # app_config.rs, hardware_profile.rs, config_backup_service.rs
│   ├── db/                             # sqlite_pool.rs, db_batch_writer.rs, metric_pruner.rs
│   ├── utils/                          # STRICT DRY: api_response, crypto_helper, path_validator, http_client,
│   │                                   # command_runner, s3_sigv4, ssrf_guard, time_formatter, polygon_math
│   ├── middlewares/                    # trusted_proxy_extractor, auth_guard (JWT + API Key), camera_rbac_guard, rate_limiter, audit_logger
│   ├── events/                         # system_event.rs, event_bus.rs, task_manager.rs
│   ├── extensions/                     # traits + s3_storage.rs, telegram_notifier.rs, zalo_notifier.rs, webhook_channel.rs
│   └── modules/                        # QUY TẮC 1-1-1 (1 file = 1 struct/chức năng)
│       ├── auth/                       # auth_controller.rs, auth_service.rs, api_key_service.rs
│       ├── discovery/                  # ws_discovery.rs, lan_port_scanner.rs, onvif_soap_client.rs,
│       │                               # brand_rtsp_signatures.rs, discovery_controller.rs
│       ├── cameras/                    # camera_controller.rs, camera_service.rs, onvif_time_sync.rs,
│       │                               # onvif_event_listener.rs, ptz_service.rs, record_schedule_evaluator.rs
│       ├── ingest/                     # camera_ingest_worker.rs, media_packet.rs, prerecord_ring_buffer.rs, media_hub.rs
│       ├── storage/                    # micro_fmp4_writer.rs, startup_crash_recovery.rs, storage_pool.rs, fifo_pruner.rs
│       ├── streaming/                  # mse_ws_handler.rs, fmp4_live_muxer.rs, pcm_audio_ws.rs, ll_hls_service.rs, whep_go2rtc_proxy.rs
│       ├── playback/                   # timeline_service.rs, fragment_stream_splicer.rs, virtual_mp4_splicer.rs, playback_controller.rs, share_service.rs
│       ├── zones/                      # zone_controller.rs, zone_service.rs, privacy_mask_renderer.rs
│       ├── plugins/                    # plugin_controller.rs, external_plugin_manager.rs, codeproject_ai_adapter.rs
│       ├── notifications/              # notification_controller.rs, notification_dispatcher.rs, alert_mode_service.rs, mqtt_bridge.rs
│       └── hardware/                   # power_supply_monitor.rs, smart_disk_monitor.rs, watchdog_service.rs
└── web/                                # Embedded Preact SPA ("type": "module", 1-1-1)
    ├── package.json
    ├── vite.config.js
    └── src/
        ├── utils/                      # apiClient.js, wsClient.js, mseCapabilities.js, i18n.js, formatters.js, validators.js
        ├── components/                 # MseVideoPlayer.jsx, MultiCamGrid.jsx, TimelineScrubber.jsx, ZonePolygonEditor.jsx...
        └── pages/                      # Login, LiveView (hỗ trợ Kiosk), Playback, CamerasOnboarding, Events, Storage, Plugins, Health
```

---

## 7. THIẾT KẾ CƠ SỞ DỮ LIỆU HỢP NHẤT (`swatch.db` — SQLITE WAL)

### 7.1. Chiến lược Chống `SQLITE_BUSY` khi Ghi 24/7 Đa Camera
- **PRAGMA chuẩn khi mở mỗi kết nối:** `journal_mode = WAL`, `synchronous = NORMAL`, `busy_timeout = 10000`, `temp_store = MEMORY`, `cache_size = -8000` (~8 MB), `foreign_keys = ON`.
- **Single-Writer Batch Actor (`DbBatchWriter`) + Multi-Reader Pool:** Tách 4 kết nối chỉ đọc phục vụ API/Timeline và **1 Actor ghi duy nhất** nhận các lệnh ghi tần suất cao qua `mpsc` (insert segment mỗi 60s/cam, ghi event, ghi `system_health`), gom thành 1 transaction `BEGIN IMMEDIATE ... COMMIT` mỗi 500ms–1s. Cơ chế này triệt tiêu 100% lỗi `SQLITE_BUSY` và giảm hao mòn flash/SD card.
- **Auto-Pruning:** `MetricPruner` chạy mỗi giờ xóa `system_health` cũ hơn `retention_health_days` và `audit_logs` cũ quá hạn; `StoragePruner` chạy theo dung lượng & `retention_*_days` (bỏ qua các bản ghi `is_pinned = 1`).

### 7.2. Danh sách Đầy đủ 14 Bảng Cốt lõi (`migrations/0001_initial_schema.sql`)

| # | Tên bảng | Các cột chính & Vai trò | Chỉ mục (Indexes) & Chiến lược Tối ưu |
| :-: | :--- | :--- | :--- |
| 1 | **`settings`** | `key` (PK), `value`, `value_type`, `updated_at` — Cấu hình hệ thống: `trusted_proxies`, `alert_mode` (`home`\|`away`\|`night`), `alerts_snoozed_until_ms`, `prerecord_secs`, `prerecord_ram_limit_pct`, ngưỡng pin Eco Mode, cổng, JWT secret. | PK `key` |
| 2 | **`users`** | `id`, `username` (UNIQUE), `password_hash` (Argon2id), `role` (`admin`\|`operator`\|`viewer`), `totp_secret_enc`, `totp_enabled`, `is_active`, `last_login_ip`, `last_login_at`, `created_at`. | `UNIQUE(username)` |
| 3 | **`api_keys`** | `id`, `user_id` (FK), `name`, `key_prefix`, `key_hash`, `role`, `expires_at`, `last_used_at`, `created_at` — Xác thực Mobile/Desktop/Script client. | `INDEX(key_prefix)` |
| 4 | **`camera_permissions`** | `id`, `subject_type` (`user`\|`api_key`), `subject_id`, `camera_id` (FK), `can_view_live`, `can_view_playback`, `can_export`, `can_ptz`, `can_configure`. | `UNIQUE(subject_type, subject_id, camera_id)` |
| 5 | **`storage_volumes`** | `id`, `uuid` (UNIQUE), `name`, `mount_path` (UNIQUE), `max_quota_bytes`, `reserved_free_bytes`, `min_free_percent` (OS Disk Safety Floor, mặc định `5–10%`), `retention_continuous_days`, `retention_event_days`, `status`, `is_default`, `created_at`. | `UNIQUE(uuid)`, `UNIQUE(mount_path)` |
| 6 | **`cameras`** | `id`, `uuid`, `name`, `ip_address`, `onvif_port`, `rtsp_port`, `brand`, `model`, `username`, `password_enc`, `ingest_engine` (`retina`\|`ffmpeg_fallback`\|`go2rtc`, mặc định `retina`), `main_rtsp_url`, `sub_rtsp_url`, `snapshot_url`, `onvif_xaddr`, `ptz_xaddr`, `events_xaddr`, `sync_time_onvif` (bool), `rtsp_transport`, `record_mode` (`always`\|`events_only`\|`disabled`), `record_schedule_json` (lịch ghi theo thứ/giờ), `record_stream` (`main`\|`sub`), `detect_source` (`onvif`\|`sub_keyframe`\|`both`\|`disabled`), `pre_record_secs`, `post_record_secs`, `storage_volume_id` (FK), `rotate_offset_sec`, `has_ptz`, `has_audio`, `has_two_way_audio`, `enabled`, `status`, `created_at`. | `INDEX(enabled, status)` |
| 7 | **`recording_segments`** | `id`, `camera_id` (FK), `volume_id` (FK), `stream_type` (`main`\|`sub`), `relative_path`, `start_time_ms`, `end_time_ms`, `duration_ms`, `size_bytes`, `video_codec`, `audio_codec`, `width`, `height`, `fps`, `has_events`, `max_event_severity`, `is_pinned`, `status` (`in_progress`\|`completed`\|`recovered`), `gop_index_blob`, `created_at`. | **Covering Index:** `idx_segments_cover(camera_id, stream_type, start_time_ms, end_time_ms, duration_ms, has_events, max_event_severity, is_pinned, status)` + `idx_prune(volume_id, is_pinned, has_events, end_time_ms)` |
| 8 | **`events`** | `id`, `event_uuid`, `camera_id` (FK), `segment_id` (FK), `event_type` (`motion`\|`onvif`\|`ai_object`\|`audio`\|`camera_offline`\|`tamper`), `label`, `confidence`, `zone_id` (FK), `start_time_ms`, `end_time_ms`, `thumbnail_path`, `bbox_json`, `metadata_json`, `is_pinned`, `offsite_sync_status` (`none`\|`pending`\|`synced`\|`failed`), `offsite_object_key`, `created_at`. | `INDEX(camera_id, start_time_ms DESC)`, `INDEX(label, start_time_ms DESC)`, `INDEX(offsite_sync_status)` |
| 9 | **`zones`** | `id`, `camera_id` (FK), `name`, `zone_type` (`detection`\|`motion_mask`\|`privacy_mask`), `polygon_norm_json`, `target_labels_json`, `min_confidence`, `color_hex`, `enabled`, `created_at`. | `INDEX(camera_id, zone_type, enabled)` |
| 10 | **`plugins`** | `id`, `name`, `plugin_type` (`codeproject_ai`\|`local_ai_sidecar`\|`vision_api`\|`s3_offsite`\|`mqtt`\|`go2rtc_sidecar`), `endpoint_url`, `config_enc_json`, `max_fps`, `timeout_ms`, `enabled`, `last_status`, `last_error`, `updated_at`. | `INDEX(plugin_type, enabled)` |
| 11 | **`notification_channels`** | `id`, `name`, `channel_type` (`telegram`\|`zalo_bot`\|`zalo_oa`\|`discord`\|`webhook`\|`mqtt`), `config_enc_json`, `attach_snapshot`, `attach_clip`, `cooldown_secs`, `enabled`, `created_at`. | `INDEX(channel_type, enabled)` |
| 12 | **`alert_rules`** | `id`, `name`, `camera_id` (FK nullable = all), `zone_id` (FK nullable), `active_modes_json` (`["away","night"]`), `trigger_types_json`, `target_labels_json`, `min_confidence`, `schedule_json`, `channel_ids_json`, `sync_offsite`, `enabled`, `created_at`. | `INDEX(camera_id, enabled)` |
| 13 | **`share_links`** | `id`, `token_hash` (UNIQUE), `camera_id` (FK), `event_id` (FK nullable), `start_time_ms`, `end_time_ms`, `password_hash`, `expires_at`, `max_views`, `view_count`, `created_by` (FK), `created_at`. | `UNIQUE(token_hash)`, `INDEX(expires_at)` |
| 14 | **`audit_logs` & `system_health`** | - `audit_logs`: `id`, `user_id`, `username`, `category`, `action`, `target_id`, `client_ip`, `details_json`, `created_at`.<br>- `system_health`: `timestamp_ms`, `cpu_usage_pct`, `mem_used_mb`, `disk_write_bps`, `cpu_temp_c`, `ac_online`, `battery_pct`, `active_cameras`, `dropped_frames`. | `INDEX(created_at)`, `INDEX(timestamp_ms)` (Auto-prune định kỳ) |

---

## 8. LỘ TRÌNH TRIỂN KHAI TỪNG GIAI ĐOẠN & DỰ THẢO HIẾN PHÁP (DRAFT CONSTITUTION)

Mỗi giai đoạn dưới đây đều khép kín và đóng gói thành **1 file binary chạy độc lập, kiểm thử được thực tế ngay** trước khi bước sang giai đoạn kế tiếp.

### 8.1. Lộ trình 6 Giai đoạn (Incremental Roadmap)

1. **🟢 Giai đoạn 1 (MVP 1): Core Skeleton, Auth/RBAC, ONVIF 3 Tầng + Time Sync & Power-Loss-Safe Recording**
   - Khởi tạo Cargo project (`mimalloc`, `lto = "thin"`), SQLite WAL + `DbBatchWriter`, bộ `src/utils/` DRY (kế thừa từ `spanel-core`), Auth JWT/API Key + `camera_permissions`, hỗ trợ `trusted_proxies`, OpenAPI spec.
   - Xây dựng **ONVIF Auto-Discovery 3 Tầng** (`WS-Discovery` + Subnet Probe chống SSRF quét thêm port `2020`, `5000` + SOAP Client lấy Profile/Stream URI + **ONVIF `SetSystemDateAndTime` đồng bộ giờ xuống camera** + 25+ Brand RTSP Matrix).
   - Xây dựng **RTSP Single-Ingest (`retina` + cột `ingest_engine`) + Pre-record RAM Ring Buffer (5–10s / >= 2 GOP, bảo vệ mềm theo `% RAM trống`) + Micro-fMP4 Segment Writer (tự cắt/mở segment mới khi đổi SPS/PPS/độ phân giải, hỗ trợ `record_schedule_json`, OS Disk Safety Floor) + Startup Crash Recovery**.
   - Xây dựng **Backup & Restore Cấu hình 1 chạm** + Embedded Preact SPA cơ bản (Đăng nhập, Wizard thêm Camera 3 tầng, Quản lý trạng thái camera/lịch ghi & ổ đĩa).
   - *Tiêu chí nghiệm thu:* Tự dò/thêm camera, tự đồng bộ giờ ONVIF và ghi hình 0% transcode; thử `kill -9` tiến trình giữa chừng khi đang ghi → khởi động lại tự cắt/khôi phục file đang ghi dở và phát được trọn vẹn phần video trước thời điểm bị kill; xuất và nhập lại cấu hình thành công trên DB mới.

2. **🔵 Giai đoạn 2 (MVP 2): ONVIF PullPoint Events, Live View Độ Trễ Thấp (Kiosk Mode) & Timeline + Export**
   - Bổ sung **`OnvifEventListener` (`CreatePullPointSubscription` / `PullMessages`)** nhận sự kiện Motion/AI từ chip camera làm nền tảng cho Event Timeline.
   - Xây dựng `LiveStreamBroadcaster` 1-ra-N: MSE fMP4 over WS (bơm ngay GOP gần nhất từ RAM buffer; tự tách `G.711` khỏi fMP4 sang WebAudio PCM, kiểm tra `MediaSource.isTypeSupported()` cho H.265 để fallback mượt), LL-HLS fallback cho iOS, JPEG Snapshot.
   - Xây dựng `FragmentStreamSplicer` (ưu tiên nối `moof+mdat` cập nhật `mfhd`/`tfdt` cho Playback & Export), `VirtualMp4Splicer` (tùy chọn Standard MP4) & `ShareService` (link chia sẻ tạm có mật khẩu/hết hạn).
   - Frontend SPA: Multi-Cam Live View Grid (`1x1`, `2x2`, `3x3`, `4x4`, `Focus`, auto-switch Sub/Main stream) + **Chế độ Kiosk / TV Wall Display** + Timeline Scrubbing 24h đa camera có vạch màu sự kiện.
   - *Tiêu chí nghiệm thu:* Mở 4–9 ô Live View (kể cả cam có audio G.711 và cam H.265 trên trình duyệt không hỗ trợ HEVC) hiển thị mượt không đen màn hình; chế độ Kiosk tự reconnect sau khi rút/cắm lại mạng camera; kéo Timeline xuất clip MP4 bằng Async Streaming I/O với mức RAM giữ ổn định.

3. **🟣 Giai đoạn 3 (MVP 3): Multi-Disk Pool, Laptop Power/S.M.A.R.T Watchdog, Home/Away/Night, Zones & PTZ**
   - Xây dựng `MultiDiskStoragePool` (`.swatch_volume_meta` guard + OS Disk Safety Floor) + 2-Tier Retention Pruner + Pin/Lock Clip.
   - Xây dựng `HardwareWatchdog`: Giám sát `/sys/class/power_supply` (cảnh báo mất điện lưới + Eco Power-Save Mode trên pin + Emergency Battery Flush), nhiệt độ CPU và S.M.A.R.T ổ cứng.
   - Xây dựng Pure-Rust Sub-stream Keyframe Luma Motion Detector + `ZonePolygonEditor` (Detection Zones & Privacy Masks) + ONVIF PTZ Control & Presets + **Chế độ `Home / Away / Night` & `Snooze` cảnh báo 1 chạm**.
   - *Tiêu chí nghiệm thu:* Vẽ đa giác Zone & Privacy Mask, điều khiển PTZ mượt; thử chuyển mode `Home`/`Away` & `Snooze`, giả lập rút sạc AC laptop và chạm sàn OS Disk Safety Floor để xác nhận cảnh báo & FIFO pruning bảo toàn 100% clip đã Pin.

4. **🟠 Giai đoạn 4 (Bản 1.0): Hệ sinh thái Plugin Ngoài — CodeProject.AI, Telegram, Zalo & S3 Offsite**
   - Xây dựng `ExternalPluginManager` với hàng đợi `Drop-Oldest`, timeout cứng và Circuit Breaker.
   - Triển khai **`CodeProject.AI` Adapter** (lọc theo nhãn & đa giác `DetectionZone`), **`TelegramNotifier`**, **`ZaloNotifier`** (Bot/OA/Bridge), **`Discord` / `Generic Webhook`**, và **`OffsiteEvidenceUploader`** tái sử dụng `S3CompatibleStorage` từ SPanel để đẩy snapshot/clip lên R2/S3 (chịu điều phối bởi `alert_rules`, `Home/Away/Night` và `Snooze`).
   - *Tiêu chí nghiệm thu:* Sự kiện có người bước vào Zone được CodeProject.AI nhận diện, gửi ảnh + clip Standard MP4 qua Telegram/Zalo và đồng bộ lên R2/S3; ngắt kết nối đột ngột server CodeProject.AI để chứng minh Circuit Breaker hoạt động và việc ghi hình không rớt 1 frame nào.

5. **🔴 Giai đoạn 5 (Bản 1.1): WebRTC/WHEP (`str0m`), Two-Way Audio, MQTT/Home Assistant, Local AI Sidecar & Multi-Arch Release (`sw`)**
   - Tích hợp `str0m` WebRTC WHEP & Two-way Audio Backchannel (+ optional `go2rtc` bridge).
   - Tích hợp MQTT Client & **Home Assistant Auto-Discovery** (Camera, Motion/AI Binary Sensor, AC/Battery/Storage Sensors, điều khiển `Home/Away/Night` & `Snooze` 2 chiều qua MQTT).
   - Phát hành template `swatch-ai-plugin` (Local ONNX/TFLite/OpenVINO/Coral sidecar có giới hạn CPU/FPS).
   - Xây dựng CLI `sw` và pipeline `make release-all` (`x86_64`, `aarch64`, `armv7`), `deploy/swatch.service` & kịch bản triển khai ban đầu *(lưu ý: nhánh TUI/menu tương tác và `uninstall.sh` rời ở giai đoạn thử nghiệm đã được quyết định thay thế hoàn toàn ở Giai đoạn 6 theo Constitution v1.2.0)*.

6. **✅ Giai đoạn 6 (1.0.0 GA — ĐÃ HOÀN TẤT theo Constitution v1.2.0): Vận hành CLI-first, Vòng đời Một Nguồn Sự thật & Cứng hóa Chuỗi cung ứng**
   - **GĐ 6.0 — Đo Baseline Thực nghiệm:** Đo thực tế RSS RAM, CPU % và khoảng hở ghi hình khi restart trên cấu hình chuẩn `1 core / 1 GB RAM, 4 camera 1080p` làm cơ sở hiệu chỉnh ngân sách khoảng hở ghi hình đề xuất (`p95 <= 10 s`, mục tiêu mở rộng `<= 6 s`).
   - **GĐ 6.1 — Bỏ TUI & Windows, Chuẩn hóa CLI Chỉ-đọc & `schema_version`:** Xóa bỏ hoàn toàn TUI (`src/cli/tui/**`, menu chọn số, crate `ratatui`/`crossterm`/`unicode-width`) và toàn bộ mã/job build Windows ngoài phạm vi; chuẩn hóa CLI kiểu Unix (`--json`, mã thoát chuẩn, không treo khi thiếu TTY), khóa CLI mở SQLite **CHỈ-ĐỌC (`SQLITE_OPEN_READ_ONLY`)** không chạy migration, bổ sung bảng `schema_version` (migration cộng thêm, tương thích ngược 1 phiên bản) và lệnh `swatch doctor`.
   - **GĐ 6.2 — `swatch install` Nguồn Sự thật Duy nhất & Install Manifest:** Thu gọn `install.sh` thành bootstrap mỏng (kiểm tra tối thiểu, tải, xác thực chữ ký + SHA-256, `exec swatch install`); đưa toàn bộ nghiệp vụ cài đặt có giao dịch (hoàn tác khi lỗi), idempotent, tự xử lý cổng bận & gói tối thiểu, preflight (`swatch doctor --preflight`), ghi **Install Manifest** (`/var/lib/swatch/install-manifest.json`), ghi log `/var/log/swatch/install-<thời gian>.log` (`swatch logs --install`) và chống lộ mật khẩu khởi tạo vào `journald` về Rust.
   - **GĐ 6.3 — `swatch uninstall` & `swatch repair` Đồng bộ Manifest:** Xóa bỏ `deploy/uninstall.sh` song song; `swatch uninstall` đọc trực tiếp từ Install Manifest, hỏi xác nhận `y/n` riêng cho từng nhóm dữ liệu hủy diệt (mặc định `N`, hiện dung lượng/số tệp, `--yes` không xóa video/ảnh nếu thiếu `--purge-videos`/`--purge-media`, đề nghị `config backup` trước khi xóa DB); thiết lập kiểm thử vòng đời tự động trong sandbox đạt **0 artifact sót**.
   - **GĐ 6.4 — Updater Chữ ký số `ed25519` & Tối thiểu hóa Khoảng hở Ghi hình:** Lịch kiểm tra mặc định `["00:00", "12:00"]` theo giờ địa phương máy chủ + jitter `0–300 s`; stream binary xuống đĩa (0 giữ trọn trong RAM), xác thực bắt buộc chữ ký `ed25519` + `SHA-256`, `SELF-TEST`, Apply Gate (chặn tự nâng MAJOR, hoãn khi đang ghi `events_only` hoặc export/upload), hoán đổi đặc quyền qua **`systemd.path` + `systemd.service` (`root`, `oneshot`)** tự xác thực chữ ký (không dùng `sudoers`), dừng các worker camera **song song** khi tắt và tự động rollback nếu hậu kiểm thất bại.
   - **GĐ 6.5 — Cứng hóa Bảo mật, Tối ưu Máy Yếu Có Số đo & Hồ sơ Sản phẩm GA:** Loại bỏ `sudoers` wildcard, bỏ nhận JWT dài hạn qua query string (thay bằng vé ngắn hạn một lần hoặc cookie cho WebSocket/stream), gộp timer thừa & giới hạn vòng lặp Luma kèm số đo CPU/RAM trước–sau, hoàn thiện đủ 6 tệp gốc (`README.md`, `LICENSE`, `SECURITY.md`, `CHANGELOG.md`, `SYSTEM_DEPS.md`, `SWATCH-ROADMAP.md`) và vượt qua trọn bộ **GA Release Gate**.

---

### 8.2. Tóm tắt Hiến pháp Dự án SWatch (Đồng bộ Constitution v1.2.0 — 2026-12-05)

Dùng làm căn cứ đối chiếu cho `/speckit-specify` → `/speckit-plan` → `/speckit-tasks` → `/speckit-implement`:

> #### SWATCH CONSTITUTION SUMMARY (v1.2.0)
> - **I. Kiến trúc Tối ưu Tự nhiên, Zero-Transcode & Không Đánh đổi UX (No UX Compromise):** Core SWatch đóng gói thành **1 binary Rust duy nhất** (Rust 2024 Edition, `mimalloc`, `rust-embed` Preact SPA), mặc định **100% Zero-Transcode Passthrough** trong luồng ghi hình và phát lại. **Không đánh đổi trải nghiệm** áp dụng cho **Web UI và luồng video** (không áp dụng cho giao diện terminal đã bị loại bỏ theo VII.a); build chính thức qua `cargo-zigbuild` (`gnu.2.31`) **chỉ gồm 3 target Linux** (`x86_64`, `aarch64`, `armv7` — Windows nằm ngoài phạm vi sản phẩm).
> - **II. Power-Loss-Safe Micro-fMP4, Rào chắn Codec & SQLite WAL (`DbBatchWriter`):** Mọi bản ghi lưu dưới dạng **Micro-fMP4** (đầu file có `ftyp+moov`, flush từng GOP `moof+mdat` 2–4s; **bắt buộc đóng segment cũ và mở segment mới ngay lập tức khi đổi độ phân giải, FPS hoặc `SPS/PPS/VPS`**) kết hợp `StartupCrashRecovery` cắt/khôi phục file đang ghi dở khi cúp điện. Khi phát MSE trên trình duyệt, **tuyệt đối không mux G.711 (PCMU/PCMA) vào fMP4** (tách sang WebAudio PCM riêng để chống đen màn hình) và kiểm tra `MediaSource.isTypeSupported()` cho H.265 để fallback mượt. Toàn bộ metadata, phân quyền, lịch ghi và cấu hình hợp nhất trong **1 file `swatch.db` (SQLite WAL)** với **1 Actor ghi theo lô (`DbBatchWriter`)**, bảng `schema_version` và Covering Indexes, cấm dùng `sqlx`/ORM nặng.
> - **III. Single-Ingest 1-ra-N, Pre-Record Theo Thời lượng/GOP & Async Streaming I/O:** Mỗi stream camera chỉ mở duy nhất **1 kết nối RTSP** tới `MediaHub` (`retina` mặc định, cho phép `ingest_engine` fallback riêng từng camera); nghiêm cấm mở thêm kết nối RTSP cho từng tab Live View, plugin hay quá trình cập nhật. `PreRecordRingBuffer` được tính theo **thời lượng & GOP** (mặc định `5–10s` hoặc tối thiểu **2 GOP hoàn chỉnh** để hỗ trợ mượt camera 2K/4K) kèm ngưỡng bảo vệ mềm theo `% RAM trống thực tế` và cho phép tùy chỉnh. Mọi tác vụ Playback/Export (ưu tiên nối fragment `moof+mdat`, kèm tùy chọn Standard MP4 cho clip ngắn) và S3 Upload phải dùng **Async Streaming I/O**, cấm đọc cả file lớn vào RAM.
> - **IV. Ranh giới Lai 80/20 & Cách ly Tuyệt đối Plugin Ngoài (Recording First):** Cấm nhúng runtime AI C++ (OpenCV/PyTorch/ONNXRuntime) hay nạp `.so` qua `libloading` vào Core binary. Mọi AI/Vision/Notifier/Sidecar ngoài phải giao tiếp qua `EventBus` và `ExternalPluginManager` với hàng đợi **`Drop-Oldest`, timeout cứng và Circuit Breaker** — plugin chậm hoặc chết tuyệt đối không được làm gián đoạn hoặc trễ luồng ghi hình 24/7.
> - **V. Bảo vệ Phần cứng Cũ, OS Disk Safety Floor & Bảo mật Hạ tầng:** Tích hợp giám sát nguồn AC/Pin (`/sys/class/power_supply`) với Eco Power-Save Mode & Emergency Battery Flush, cảnh báo S.M.A.R.T ổ cứng và **OS Disk Safety Floor** (luôn chừa trống tối thiểu 5–10% hoặc ngưỡng GB cấu hình được). Hỗ trợ `trusted_proxies`, bảo vệ probe URL bằng `ssrf_guard`, mã hóa secrets bằng `AES-256-GCM`, áp dụng **Per-Camera RBAC**, bắt buộc chữ ký số `ed25519` cho cập nhật, cấm `sudoers` wildcard cho lệnh có đối số tự do, cấm nhận JWT dài hạn qua query string (dùng vé ngắn hạn một lần hoặc cookie cho WS/stream) và cấm ghi bí mật vào log/`journald`.
> - **VI. Quy tắc 1-1-1, Strict DRY (`utils/`), Nghiệm thu Incremental & Tính năng Thực dụng Ngày đầu:** Áp dụng **1 Tính năng = 1 Struct/Component = 1 File** cho cả Rust và Preact; mọi logic dùng chung từ lần 2 tách về `src/utils/` hoặc `web/src/utils/`. Core hỗ trợ đầy đủ 5 tiện ích thực dụng (ONVIF `SetSystemDateAndTime`, lịch ghi hình theo khung giờ, Backup/Restore cấu hình 1 chạm, chế độ `Home/Away/Night` + `Snooze`, Kiosk/TV Wall) theo lộ trình từng giai đoạn khép kín — mỗi giai đoạn phải biên dịch ra binary chạy độc lập, kèm số đo thực nghiệm trước/sau cho tối ưu máy yếu.
> - **VII. Vận hành CLI-first & Vòng đời Cài đặt – Cập nhật – Gỡ cài đặt (Một Nguồn Sự thật):** Cấm tuyệt đối TUI/menu tương tác và thư viện TUI; vận hành bằng CLI chuẩn Unix (`--json`, mã thoát chuẩn, không treo khi thiếu TTY), mở SQLite **chỉ-đọc** không chạy migration/polling DB từ CLI. `swatch install` (kèm preflight, giao dịch hoàn tác, log `/var/log/swatch/install-*.log`) và `swatch uninstall` / `repair` dùng chung **Install Manifest** (`/var/lib/swatch/install-manifest.json`) là nguồn sự thật duy nhất (cấm script gỡ song song, mọi thay đổi tạo artifact hệ thống phải đồng bộ vòng đời và đạt kiểm thử sandbox 0 artifact sót). Cập nhật tự động bật mặc định lúc `00:00` & `12:00` giờ địa phương (+ jitter `0–300 s`), stream xuống đĩa, bắt buộc chữ ký `ed25519`, áp dụng đặc quyền qua `systemd.path` + `systemd.service` (`root`, `oneshot`) không dùng `sudoers`, dừng worker camera song song với ngân sách khoảng hở ghi hình đề xuất `p95 <= 10 s` / mở rộng `<= 6 s` (đã xác minh thực nghiệm trong `baseline-metrics.md`) và rollback tự động trên nền `schema_version` tương thích ngược 1 phiên bản.
