# SWatch Local AI Sidecar (`swatch-ai-plugin`)

Template plugin nhận diện đối tượng AI chạy tách tiến trình ngoài SWatch Core theo ranh giới **Lai 80/20 Pure Rust Core**:

- SWatch Core (Rust) áp `PrivacyMaskRenderer` lên JPEG, đẩy khung hình qua hàng đợi `Drop-Oldest (1)` + `Circuit Breaker (5 lỗi / 30s)` sang sidecar qua HTTP `/v1/vision/detection`.
- Sidecar Python trả JSON tương thích CodeProject.AI (`predictions: [{label, confidence, x_min, y_min, x_max, y_max}]`).

## Chạy nhanh không cần phụ thuộc (Mock / CI Mode)

```bash
SWATCH_AI_MOCK=1 SWATCH_AI_PORT=8000 python3 plugins/swatch-ai-plugin/server.py
```

## Chạy bằng Docker Compose (ONNX CPU)

```bash
cd plugins/swatch-ai-plugin
docker compose up -d
```

Sau đó trên trang **Plugins & AI** của SWatch, thêm plugin loại `local_ai_sidecar` trỏ tới `http://127.0.0.1:8000` và bấm **Kiểm tra kết nối**.
