# Nhật Ký Phụ Thuộc Hệ Thống (SYSTEM_DEPS.md)

Tệp này ghi nhận các gói hệ thống hoặc công cụ bên ngoài (nếu có) được cài đặt bổ sung phục vụ biên dịch, kiểm thử hoặc vận hành **SWatch NVR Core (`v1.0.0`)**. Thư viện ngôn ngữ cục bộ (`Cargo.toml`, `web/node_modules`) không thuộc phạm vi danh sách này.

| Thời gian | Tên gói | Nơi cài đặt | Lệnh đã dùng | Mục đích |
| :--- | :--- | :--- | :--- | :--- |
| 2026-12-06 00:15 +07 | *(Không phát sinh gói hệ thống ngoài mặc định khi đóng gói 1.0.0 GA)* | — | — | Khi chạy `swatch install` trên máy chủ đích, mọi gói tối thiểu tự cài bổ sung (`ca-certificates`, `tzdata`) sẽ được trình cài đặt tự ghi nối tiếp vào tệp này và vào `install-manifest.json`. |
