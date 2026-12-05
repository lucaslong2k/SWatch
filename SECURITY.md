# Chính Sách Bảo Mật SWatch (Security Policy)

## 1. Phiên Bản Được Hỗ Trợ

| Nhánh phiên bản | Trạng thái hỗ trợ | Ghi chú |
| :--- | :---: | :--- |
| `1.0.x` (`stable`) | Đang hỗ trợ | Bản phát hành chính thức 1.0 GA cho Linux `glibc >= 2.31` (`x86_64`, `aarch64`, `armv7`) |
| `< 1.0.0` | Ngừng hỗ trợ | Các bản tiền phát hành nội bộ trước GA |

---

## 2. Báo Cáo Lỗ Hổng Bảo Mật

Vui lòng **không** mở Issue công khai cho lỗ hổng bảo mật chưa được vá.

1. Sử dụng tính năng **GitHub Security Advisories** (*Report a vulnerability*) trên kho mã nguồn chính thức của SWatch để gửi báo cáo kín.
2. Cung cấp đầy đủ: phiên bản (`swatch version`), kiến trúc CPU, bước tái hiện, tác động dự kiến và đề xuất khắc phục (nếu có).
3. Cam kết phản hồi:
   - Xác nhận tiếp nhận trong vòng **48 giờ**.
   - Đánh giá mức độ nghiêm trọng và kế hoạch vá trong vòng **7 ngày**.
   - Phát hành bản vá ký số `PATCH` (`1.0.x`) và công bố khuyến cáo sau khi bản vá đã sẵn sàng trên kênh `stable`.

---

## 3. Kiến Trúc An Ninh Cốt Lõi (1.0 GA)

### 3.1. Chuỗi Cung Ứng Ký Số Khóa Kép `ed25519`
- Mọi tệp thực thi phát hành (`swatch-linux-x86_64`, `swatch-linux-aarch64`, `swatch-linux-armv7`), tệp `SHA256SUMS` (`SHA256SUMS.sig`) và bảng kê `latest-manifest.json` đều được ký bằng thuật toán **Ed25519** (`ring::signature`).
- Binary SWatch nhúng cứng đồng thời **2 khóa công khai tin cậy**:
  - **Khóa chính (`PRIMARY_RELEASE_PUBKEY_HEX`)**: `5415f604ecc3c826ed487ce9198b6825ba5611b5c47273bc21457df3d315b996` (dùng trong pipeline CI phát hành bảo vệ bởi GitHub Environment Secrets).
  - **Khóa dự phòng ngoại tuyến (`BACKUP_OFFLINE_PUBKEY_HEX`)**: `a20d7a89e467c10849f0dcf878bde78664aa9730e5cd6d75a1e77b9d43c85a59` (lưu ngoại tuyến để xoay vòng khóa khẩn cấp nếu khóa chính bị lộ).
- Cả bộ cài đặt (`swatch install --verify-bootstrap`) lẫn bộ cập nhật (`updater_service` và `swatch update apply-staged`) đều xác thực độc lập mã băm `SHA-256` và chữ ký `ed25519` trước khi thực thi hay tráo tệp thực thi. Mọi gói thiếu chữ ký, sai chữ ký hoặc sai mã băm đều bị từ chối tức thì (`Rejected`).

### 3.2. Tách Biệt Đặc Quyền (Không Dùng `sudoers`)
- Dịch vụ chính `swatch.service` chạy dưới tài khoản không đặc quyền `swatch:swatch` với `NoNewPrivileges=true` và `ProtectSystem=full`, không có quyền ghi vào `/usr/local/bin` và **không bao giờ** gọi `sudo`.
- Thao tác tráo tệp thực thi khi cập nhật được tách riêng sang đơn vị `systemd.path` (`swatch-apply.path`) kích hoạt `swatch-apply.service` (`root`, `oneshot`). Đơn vị `root` tự xác thực lại chữ ký `ed25519` và mã băm `SHA-256` trước khi tráo, và tự hoàn tác về `/usr/local/bin/swatch.prev` trong vòng `<= 60 giây` nếu hậu kiểm `GET /api/v1/health` thất bại.
- Thao tác cấp quyền thư mục lưu trữ từ Web UI/API trả mã `403 STORAGE_PERMISSION_REQUIRED` kèm lệnh rõ ràng để quản trị viên chủ động chạy `sudo swatch storage grant "<path>"`. Mọi tệp `/etc/sudoers.d/swatch-storage` cũ đều bị xóa tự động khi cài đặt hoặc sửa chữa.

### 3.3. Bảo Vệ Xác Thực, Bí Mật & Dữ Liệu
- Khởi tạo tài khoản quản trị: cài đặt có TTY sinh mật khẩu ngẫu nhiên 16 ký tự in đúng 1 lần ra màn hình (không ghi log/`journald`) và buộc đổi mật khẩu ở lần đăng nhập đầu tiên (`403 MUST_CHANGE_PASSWORD`); cài đặt tự động không TTY khóa tài khoản (`password_locked = 1`) cho tới khi chạy `sudo swatch passwd admin`.
- Cấm hoàn toàn truyền JWT hoặc API Key qua query string (`?token=`, `?api_key=` bị từ chối `401`). Các kết nối WebSocket / luồng phát trực tiếp dùng cookie `HttpOnly` (`swatch_session`), header `Authorization: Bearer` / `X-API-Key`, hoặc vé ngắn hạn dùng 1 lần (`POST /api/v1/auth/stream-ticket` → `?ticket=`, thời hạn cứng `30 giây`, hủy ngay sau lần dùng đầu tiên).
- Mật khẩu băm bằng `Argon2id`; thông tin nhạy cảm trong cơ sở dữ liệu mã hóa bằng `AES-256-GCM`; kiểm tra URL thiết bị bằng `ssrf_guard`; che thông tin xác thực trong URL trước khi ghi nhật ký.
