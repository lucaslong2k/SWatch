# Quickstart & GA Release Gate Validation: SWatch 1.0 GA

**Feature**: `010-ga-product-readiness`  
**Date**: 2026-12-05

Tài liệu này mô tả quy trình chạy kiểm chứng thực nghiệm từ đầu đến cuối cho bản nâng cấp **SWatch 1.0 GA**, đối chiếu trực tiếp với các hợp đồng tại [cli-commands-and-exit-codes.md](./contracts/cli-commands-and-exit-codes.md) và [lifecycle-and-signed-updater.md](./contracts/lifecycle-and-signed-updater.md).

---

## 1. Điều Kiện Tiên Quyết

- Hệ điều hành Linux `glibc >= 2.31` (`x86_64`, `aarch64` hoặc `armv7`), trình biên dịch Rust `1.85+` (Edition 2024) và Node.js `20+` (để đóng gói giao diện Web SPA).
- Không yêu cầu quyền `root` khi chạy bộ kiểm thử vòng đời tự động (sử dụng biến môi trường cô lập `SWATCH_LIFECYCLE_SANDBOX_DIR`).

---

## 2. Giai Đoạn 0: Đo Số Liệu Baseline Trước Khi Tối Ưu

Trước khi thay đổi mã nguồn vận hành, đo và lưu lại mốc tham chiếu trên môi trường giới hạn `1 CPU / 1 GB RAM` (ví dụ qua `systemd-run --scope -p CPUQuota=100% -p MemoryMax=1G` hoặc container giới hạn tài nguyên) với 4 luồng camera `1080p`:

1. Ghi nhận kích thước tệp thực thi `target/release/swatch` hiện tại (`ls -lh target/release/swatch`).
2. Khởi chạy dịch vụ với 4 camera đang ghi liên tục (`always`), đo trong 5 phút ổn định:
   - Bộ nhớ thường trú (`VmRSS` trong `/proc/<PID>/status`), `% CPU` trung bình và số lần đánh thức ngữ cảnh (`voluntary_ctxt_switches` / giây).
   - Thực hiện khởi động lại dịch vụ và đo khoảng cách thời gian `start_time_ms(segment_sau) - end_time_ms(segment_trước)` trên cả 4 camera để lấy phân vị `p50` / `p95` baseline.

---

## 3. Kiểm Chứng Tầng CLI & Chế Độ Chỉ-Đọc (`GA-1`, `SC-005`, `SC-006`)

```bash
# 1. Build Web SPA & binary phát hành, xác nhận không còn phụ thuộc TUI
cd web && npm run build && cd ..
cargo tree | grep -E "ratatui|crossterm|unicode-width" && exit 1 || echo "CLEAN: 0 TUI crates"
cargo build --release

# 2. Gọi không đối số -> in trạng thái gọn và thoát ngay (mã thoát 0, không treo)
./target/release/swatch --data-dir /tmp/swatch-ga-check </dev/null

# 3. Kiểm tra đầu ra thuần văn bản với NO_COLOR và định dạng JSON sạch trên stdout
NO_COLOR=1 ./target/release/swatch doctor --preflight
./target/release/swatch doctor --preflight --json | jq -e '.schema_version == "1.0"'

# 4. Kiểm tra không treo khi thiếu TTY và thiếu --yes (phải trả mã thoát 5)
./target/release/swatch uninstall --data-dir /tmp/swatch-ga-check </dev/null; test $? -eq 5
```

---

## 4. Kiểm Chứng Vòng Đời Sandbox `0 Artifact Sót` (`GA-2`, `GA-3`, `SC-001`, `SC-002`)

```bash
SANDBOX="$(mktemp -d)"
find "$SANDBOX" | sort > /tmp/before-snapshot.txt

# 1. Kiểm tra --dry-run không tạo tệp nào trong sandbox
SWATCH_LIFECYCLE_SANDBOX_DIR="$SANDBOX" ./target/release/swatch install --dry-run --yes
find "$SANDBOX" | sort | diff -u /tmp/before-snapshot.txt -

# 2. Cài đặt thật trong sandbox -> thêm ổ lưu trữ phụ -> sửa chữa -> gỡ sạch toàn bộ
SWATCH_LIFECYCLE_SANDBOX_DIR="$SANDBOX" ./target/release/swatch install --yes --no-start
SWATCH_LIFECYCLE_SANDBOX_DIR="$SANDBOX" ./target/release/swatch repair
SWATCH_LIFECYCLE_SANDBOX_DIR="$SANDBOX" ./target/release/swatch uninstall --yes --purge-all

# 3. Đối chiếu hệ tệp trước và sau -> bắt buộc khớp 100% (0 artifact sót)
find "$SANDBOX" | sort | diff -u /tmp/before-snapshot.txt -
rm -rf "$SANDBOX" /tmp/before-snapshot.txt
```

---

## 5. Cổng Nghiệm Thu Phát Hành Chính Thức (`GA Release Gate` — `GA-4`, `GA-5`, `GA-6`)

Chạy trọn bộ kiểm tra bắt buộc (nhớ tắt mọi tiến trình thử nghiệm nếu có khởi chạy thủ công và xác nhận bằng `ps -p <PID>` / `ss -ltnp`):

```bash
# 1. Kiểm tra tĩnh và toàn bộ bộ test tự động với 0 cảnh báo
cargo clippy --all-targets -- -D warnings
RUSTFLAGS="-D warnings" cargo test --all-targets -- --test-threads=4

# 2. Chạy riêng các cổng kiểm định trọng tâm GA:
# - Từ chối 100% bản cập nhật không chữ ký / sai chữ ký ed25519 & tự hoàn tác <= 60s
cargo test --test ga_signed_updater_and_rollback_test
# - Vòng đời cài đặt / hoàn tác lỗi giữa chừng / gỡ cài đặt 0 artifact sót
cargo test --test ga_lifecycle_sandbox_test
# - CLI chỉ-đọc, mã thoát chuẩn, chống lộ ?token= và đổi mật khẩu lần đầu
cargo test --test ga_cli_and_security_hardening_test

# 3. Kiểm tra đủ 6 tệp hồ sơ gốc của sản phẩm
for f in README.md LICENSE SECURITY.md CHANGELOG.md SYSTEM_DEPS.md SWATCH-ROADMAP.md; do
  test -s "$f" && echo "OK: $f" || { echo "MISSING: $f"; exit 1; }
done
```
