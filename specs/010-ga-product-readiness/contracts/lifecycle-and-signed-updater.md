# Contract: Vòng Đời Hệ Thống, Cập Nhật Ký Số `ed25519` & Giao Tiếp Bảo Mật HTTP/WS

**Contract Version**: `1.0.0`  
**Feature**: `010-ga-product-readiness`

---

## 1. Hợp Đồng Bootstrap & Giao Dịch Cài Đặt (`deploy/install.sh` → `swatch install`)

1. **`deploy/install.sh` (Bootstrap mỏng xác thực kép)**:
   - Không chứa bản sao tệp đơn vị `swatch.service`, không tạo tài khoản, không tạo `sudoers`.
   - Chỉ thực hiện: (a) kiểm tra `id -u == 0`, hệ điều hành Linux (từ chối rõ Alpine/`musl`), kiến trúc (`x86_64` / `aarch64` / `armv7l`), `glibc >= 2.31`, sự tồn tại của `systemctl`; (b) đảm bảo có `curl` và `ca-certificates` tối thiểu để kết nối HTTPS; (c) tải tệp thực thi `swatch-linux-<arch>`, `SHA256SUMS` và chữ ký `SHA256SUMS.sig` vào thư mục tạm an toàn (`mktemp -d`, quyền `0700`), kiểm tra khớp `sha256sum` và nếu máy chủ có sẵn `openssl` (`>= 1.1.1`) thì xác thực ngay chữ ký `ed25519` bằng khóa công khai ghim sẵn trước khi chạy; (d) chuyển giao bằng `exec "$TMP_DIR/swatch" install --verify-bootstrap "$TMP_DIR/SHA256SUMS" "$TMP_DIR/SHA256SUMS.sig" "$@"` để chính binary Rust dùng `ring` tự xác thực bắt buộc chữ ký `ed25519` + mã băm của mình **trước khi tạo hoặc sửa bất kỳ tệp hệ thống nào**.
2. **`swatch install` (Nguồn sự thật duy nhất)**:
   - Mở khóa độc quyền `/var/lock/swatch-lifecycle.lock` và mở tệp nhật ký `/var/log/swatch/install-YYYYmmdd-HHMMSS.log` (ghi song song màn hình + tệp với định dạng `[ISO_TIME] [STEP_ID] [PASS|WARN|FAIL] <message>`).
   - Chạy trọn bộ `doctor --preflight`: nếu có bất kỳ mục `FAIL` nào, in hướng dẫn sửa và thoát mã `1` **trước khi tạo/sửa bất kỳ tệp hệ thống nào**.
   - Nếu `--dry-run`: in toàn bộ kế hoạch hành động và thoát `0`.
   - Ngược lại, thực thi tuần tự kèm đẩy vào ngăn xếp hoàn tác (`UndoStack`):
     1. Cài gói hệ thống tối thiểu còn thiếu (nếu không truyền `--skip-deps`), ghi vào `SYSTEM_DEPS.md` (khi chạy trong môi trường dự án) và `install-manifest.json`.
     2. Tạo nhóm/tài khoản hệ thống `swatch` (nếu chưa có).
     3. Dừng dịch vụ cũ (nếu là chạy lại nâng cấp/sửa chữa), xóa sạch cấu hình đặc quyền cũ `/etc/sudoers.d/swatch-storage` (nếu tồn tại từ bản cũ).
     4. Cài tệp thực thi `/usr/local/bin/swatch` (`0755`), tạo liên kết `/usr/local/bin/sw`, khởi tạo `/var/lib/swatch`, `/var/lib/swatch/staged`, `/var/lib/swatch/backups`, `/var/log/swatch` và thư mục ghi hình mặc định.
     5. Mở `SqlitePool` chạy `schema_migrator`, chọn cổng trống (mặc định `8080`, nếu bận tự dò `8081..=8099`, `18080..=18099`), khởi tạo tài khoản `admin` nếu bảng `users` trống:
        - `stdout` là TTY: sinh mật khẩu ngẫu nhiên 16 ký tự, đặt `must_change_password = 1`, `password_locked = 0`, giữ mật khẩu trong bộ nhớ để chỉ in đúng 1 lần ở khung tổng kết cuối cài đặt (không ghi vào tệp log).
        - Không có TTY (và không truyền mật khẩu sẵn): đặt `password_locked = 1`, không in mật khẩu ra đầu ra, in hướng dẫn chạy `sudo swatch passwd admin`.
     6. Ghi 3 đơn vị nhúng sẵn (`swatch.service`, `swatch-apply.path`, `swatch-apply.service`), ghi nguyên tử `/var/lib/swatch/install-manifest.json`, chạy `systemctl daemon-reload`, kích hoạt `swatch.service` + `swatch-apply.path`, và chờ dịch vụ báo `active` (`READY=1`).
   - Nếu bất kỳ bước nào lỗi trên máy cài mới: duyệt ngược `UndoStack` gỡ sạch mọi tệp/đơn vị/tài khoản vừa tạo trong phiên đó, đóng nhật ký cài đặt và thoát mã `1`.

---

## 2. Hợp Đồng Đơn Vị Cập Nhật Tách Biệt Đặc Quyền & Tự Hoàn Tác (`≤ 60 giây`)

- **`swatch.service`**:
  - Chạy dưới `User=swatch`, `Group=swatch`, `Type=notify`, `NotifyAccess=main`, `WatchdogSec=60`, `Restart=always`, `RestartSec=1`, `NoNewPrivileges=true`, `ProtectSystem=full` (tài khoản `swatch` **không** có quyền ghi `/usr/local/bin` và **không** có tệp `sudoers`).
- **`swatch-apply.path` + `swatch-apply.service`**:
  - `swatch-apply.path` theo dõi `PathExists=/var/lib/swatch/staged/apply-trigger.json`.
  - `swatch-apply.service` chạy `Type=oneshot`, `User=root`, `ExecStart=/usr/local/bin/swatch update apply-staged --data-dir /var/lib/swatch`:
    1. Xóa ngay `apply-trigger.json` sau khi đọc để không kích hoạt lặp vô hạn.
    2. Mở `/var/lib/swatch/staged/swatch.staged`, tính lại `SHA-256` trên luồng và xác thực chữ ký `ed25519` đối chiếu 2 khóa công khai nhúng cứng trong chính `/usr/local/bin/swatch` đang chạy quyền `root`. Nếu sai chữ ký/mã băm → xóa ngay `swatch.staged`, ghi cảnh báo bảo mật vào `/var/log/swatch/update.log` & `update-status.json`, thoát `1` (không chạm tới dịch vụ đang ghi hình).
    3. Chạy kiểm tra tự thân: `swatch.staged version --json` trong môi trường cô lập (timeout `5 giây`).
    4. Sao lưu nguyên tử `/usr/local/bin/swatch` sang `/usr/local/bin/swatch.prev` và đổi tên tệp mới đã cấp quyền `0755` vào `/usr/local/bin/swatch`.
    5. Khởi động lại `swatch.service` và bước vào vòng lặp **`POST-VERIFY` (tối đa `40 giây`)**: kiểm tra `swatch.service` ở trạng thái `active` (đã gửi `READY=1`) và `GET http://127.0.0.1:<port>/api/v1/health` trả `200 OK`.
    6. Nếu dịch vụ mới sập hoặc quá `40 giây` không vượt qua `POST-VERIFY`: khôi phục ngay `/usr/local/bin/swatch.prev -> /usr/local/bin/swatch`, khởi động lại `swatch.service` và xác nhận bản cũ lên lại trong phần ngân sách thời gian còn lại (tổng thời gian từ lúc bắt đầu áp dụng tới khi khôi phục xong **`≤ 60 giây`**).

---

## 3. Hợp Đồng Gỡ Cài Đặt (`swatch uninstall`)

| Chế Độ Gọi | Thành Phần Hệ Thống (binary, symlink, units, lock) | Video Đã Ghi (`storage_volumes`) | Ảnh / Clip Bằng Chứng | DB & Sao Lưu Cấu Hình (`backups/`, `.swatch_backups/`) | Nhật Ký (`/var/log/swatch`) | User/Group `swatch` |
|------------|----------------------------------------------------|----------------------------------|-----------------------|--------------------------------------------------------|-----------------------------|---------------------|
| Tương tác (có TTY, không cờ) | Xóa | Hỏi `y/N` (mặc định `N`, hiện số tệp + dung lượng từng ổ) | Hỏi `y/N` (mặc định `N`, hiện số tệp + dung lượng) | Đề nghị `config backup`, sau đó hỏi `y/N` (mặc định `N`) | Hỏi `y/N` (mặc định `N`) | Hỏi `y/N` (mặc định `N`) |
| `sw uninstall --yes` | Xóa tự động | **GIỮ NGUYÊN** | **GIỮ NGUYÊN** | **GIỮ NGUYÊN** (chỉ xóa khi có `--purge-db` hoặc `--purge-all`) | **GIỮ NGUYÊN** (chỉ xóa khi có `--purge-logs` hoặc `--purge-all`) | Chỉ xóa khi không còn thư mục dữ liệu nào thuộc `swatch` được giữ lại |
| `sw uninstall --yes --purge-videos --purge-media --purge-db --purge-logs` (hoặc `--purge-all`) | Xóa sạch 100% | Xóa sạch video SWatch + `.swatch_volume_meta` + `.swatch_backups` | Xóa sạch ảnh/clip | Xóa sạch DB + `backups/` + `install-manifest.json` | Xóa sạch `/var/log/swatch` | Xóa sạch `swatch` user/group → **0 artifact sót** |

---

## 4. Hợp Đồng API Bảo Mật & Tương Thích Ngược (`/api/v1/*`)

Tất cả endpoint hiện hữu của `swatch-client` và Web UI giữ nguyên 100% đường dẫn và cấu trúc phản hồi, chỉ bổ sung/siết chặt các điểm sau:

1. **Loại bỏ JWT/API-Key trên URL Query String & Bổ sung Vé Luồng Dùng Một Lần**:
   - Mọi request mang `?token=` hoặc `?api_key=` không kèm cookie `swatch_session` hay header `Authorization` / `X-API-Key` sẽ nhận `401 Unauthorized`.
   - Endpoint mới: `POST /api/v1/auth/stream-ticket` (yêu cầu đã xác thực qua cookie hoặc header):
     - Request body (tùy chọn): `{ "scope_path_prefix": "/api/v1/streams/1/" }`
     - Response `200 OK`: `{ "success": true, "data": { "ticket": "<hex_64>", "expires_in_secs": 30 } }`
     - Cho phép đổi 1 lần duy nhất qua `?ticket=<hex_64>` khi mở WebSocket hoặc luồng phát trực tiếp/xem lại.
2. **Bắt Buộc Đổi Mật Khẩu Lần Đầu (`must_change_password`)**:
   - `POST /api/v1/auth/login` và `GET /api/v1/auth/me` bổ sung trường boolean `"must_change_password": true | false` trong `data.user`.
   - Khi `must_change_password == true`, mọi endpoint ngoài `/api/v1/auth/{me,change-password,logout}` trả `403 Forbidden` với `"code": "MUST_CHANGE_PASSWORD"`. Sau khi gọi `POST /api/v1/auth/change-password` thành công, hệ thống đặt `must_change_password = 0`.
3. **Thêm Thư Mục Lưu Trữ Chưa Có Quyền Ghi (`POST /api/v1/storage/volumes`)**:
   - Khi thư mục đích từ chối quyền ghi của tài khoản `swatch`, API trả `403 Forbidden` (thay vì gọi `sudo -n`):
     ```json
     {
       "success": false,
       "code": "STORAGE_PERMISSION_REQUIRED",
       "error": "Thư mục chưa cấp quyền ghi cho dịch vụ SWatch.",
       "grant_command": "sudo swatch storage grant \"/mnt/hdd2/swatch\""
     }
     ```
4. **Điểm Cuối WebRTC (`POST /api/v1/streams/{id}/whep`)**:
   - Khi `go2rtc` đang bật: chuyển tiếp chuẩn sang `go2rtc` (`201 Created`, header `X-SWatch-WHEP-Mode: go2rtc`).
   - Khi `go2rtc` đang tắt: trả `503 Service Unavailable` với thông báo rõ cần kích hoạt cầu nối `go2rtc` (không còn nhánh `"direct-experimental"`).
