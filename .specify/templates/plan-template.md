# Implementation Plan: [FEATURE]

**Branch**: `[###-feature-name]` | **Date**: [DATE] | **Spec**: [link]

**Input**: Feature specification from `/specs/[###-feature-name]/spec.md`

**Note**: This template is filled in by the `/speckit-plan` command; its definition describes the execution workflow.

## Summary

[Extract from feature spec: primary requirement + technical approach from research]

## Technical Context

<!--
  ACTION REQUIRED: Replace the content in this section with the technical details
  for the project. The structure here is presented in advisory capacity to guide
  the iteration process.
-->

**Language/Version**: [e.g., Python 3.11, Swift 5.9, Rust 1.75 or NEEDS CLARIFICATION]

**Primary Dependencies**: [e.g., FastAPI, UIKit, LLVM or NEEDS CLARIFICATION]

**Storage**: [if applicable, e.g., PostgreSQL, CoreData, files or N/A]

**Testing**: [e.g., pytest, XCTest, cargo test or NEEDS CLARIFICATION]

**Target Platform**: [e.g., Linux server, iOS 15+, WASM or NEEDS CLARIFICATION]

**Project Type**: [e.g., library/cli/web-service/mobile-app/compiler/desktop-app or NEEDS CLARIFICATION]

**Performance Goals**: [domain-specific, e.g., 1000 req/s, 10k lines/sec, 60 fps or NEEDS CLARIFICATION]

**Constraints**: [domain-specific, e.g., <200ms p95, <100MB memory, offline-capable or NEEDS CLARIFICATION]

**Scale/Scope**: [domain-specific, e.g., 10k users, 1M LOC, 50 screens or NEEDS CLARIFICATION]

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design against `.specify/memory/constitution.md` (v1.2.0 — ALL 7 PRINCIPLES).*

| Principle | Compliance Check |
|-----------|------------------|
| I. Kiến trúc Tối ưu Tự nhiên, Zero-Transcode & Không Đánh đổi UX | 1 binary Rust (`mimalloc`, `rust-embed` Preact SPA), 0% CPU transcode trong Core; Không đánh đổi UX chỉ áp dụng cho Web UI và luồng video (không áp dụng cho terminal); chỉ build cho 3 target Linux `glibc 2.31+` (`x86_64`, `aarch64`, `armv7`), không có mã hoặc target Windows. |
| II. Power-Loss-Safe Micro-fMP4, Rào chắn Codec & SQLite WAL (`DbBatchWriter`) | Ghi Micro-fMP4 chịu mất điện, tách segment khi đổi `SPS/PPS/VPS`, tách G.711 khỏi MSE fMP4; 1 file `swatch.db` duy nhất qua `DbBatchWriter`, quản lý migration cộng thêm & tương thích ngược 1 phiên bản qua bảng `schema_version`. |
| III. Single-Ingest 1-ra-N, Pre-Record GOP & Async Streaming I/O | Duy nhất 1 phiên RTSP trên mỗi stream camera (kể cả khi cập nhật hoặc nhiều người xem); mọi Playback/Export/Download/Upload dùng Async Streaming I/O, không giữ trọn file lớn trong RAM. |
| IV. Ranh giới Lai 80/20 & Cách ly Tuyệt đối Plugin Ngoài | Không nhúng runtime AI C++ hoặc `.so` vào Core; plugin ngoài cách ly qua hàng đợi `Drop-Oldest`, timeout cứng và Circuit Breaker; luồng ghi hình 24/7 bất khả xâm phạm. |
| V. Bảo vệ Phần cứng Cũ, OS Disk Safety Floor & Bảo mật Hạ tầng | Đảm bảo `.swatch_volume_meta`, sàn trống ổ đĩa, `ssrf_guard`, `AES-256-GCM`, Per-Camera RBAC; cập nhật bắt buộc chữ ký số `ed25519`; cấm `sudoers` wildcard cho lệnh có đối số tự do; cấm nhận JWT dài hạn qua query string (dùng vé ngắn hạn một lần hoặc cookie cho WS/stream); cấm ghi bí mật vào log/`journald`. |
| VI. Quy tắc 1-1-1, Strict DRY (`utils/`) & Nghiệm thu Incremental | 1 Tính năng = 1 Struct/Component = 1 File, tách logic dùng chung về `src/utils/` hoặc `web/src/utils/`; mỗi giai đoạn đóng gói binary chạy độc lập; tối ưu hiệu năng máy yếu bắt buộc kèm số đo thực nghiệm trước/sau. |
| VII. Vận hành CLI-first & Vòng đời Cài đặt – Cập nhật – Gỡ cài đặt | CLI-only (cấm TUI/menu tương tác và crate TUI), có `--json`, không treo khi thiếu TTY; CLI mở SQLite CHỈ-ĐỌC (`SQLITE_OPEN_READ_ONLY`), không chạy migration hay polling DB; cài đặt/gỡ cài đặt/sửa chữa dùng nguồn sự thật duy nhất trong Rust theo **Install Manifest** (`/var/lib/swatch/install-manifest.json`), cập nhật đồng bộ trong cùng thay đổi kèm kiểm thử sandbox 0 artifact sót; cập nhật đặc quyền qua `systemd.path` + `systemd.service` (`root`, `oneshot`) tự xác thực chữ ký, dừng worker camera song song trong ngân sách khoảng hở ghi hình đo được. |

## Project Structure

### Documentation (this feature)

```text
specs/[###-feature]/
├── plan.md              # This file (/speckit-plan command output)
├── research.md          # Phase 0 output (/speckit-plan command)
├── data-model.md        # Phase 1 output (/speckit-plan command)
├── quickstart.md        # Phase 1 output (/speckit-plan command)
├── contracts/           # Phase 1 output (/speckit-plan command)
└── tasks.md             # Phase 2 output (/speckit-tasks command - NOT created by /speckit-plan)
```

### Source Code (repository root)
<!--
  ACTION REQUIRED: Replace the placeholder tree below with the concrete layout
  for this feature. Delete unused options and expand the chosen structure with
  real paths (e.g., apps/admin, packages/something). The delivered plan must
  not include Option labels.
-->

```text
# [REMOVE IF UNUSED] Option 1: Single project (DEFAULT)
src/
├── models/
├── services/
├── cli/
└── lib/

tests/
├── contract/
├── integration/
└── unit/

# [REMOVE IF UNUSED] Option 2: Web application (when "frontend" + "backend" detected)
backend/
├── src/
│   ├── models/
│   ├── services/
│   └── api/
└── tests/

frontend/
├── src/
│   ├── components/
│   ├── pages/
│   └── services/
└── tests/

# [REMOVE IF UNUSED] Option 3: Mobile + API (when "iOS/Android" detected)
api/
└── [same as backend above]

ios/ or android/
└── [platform-specific structure: feature modules, UI flows, platform tests]
```

**Structure Decision**: [Document the selected structure and reference the real
directories captured above]

## Complexity Tracking

> **Fill ONLY if Constitution Check has violations that must be justified**

| Violation | Why Needed | Simpler Alternative Rejected Because |
|-----------|------------|-------------------------------------|
| [e.g., 4th project] | [current need] | [why 3 projects insufficient] |
| [e.g., Repository pattern] | [specific problem] | [why direct DB access insufficient] |
