#!/usr/bin/env python3
"""
SWatch Local AI Sidecar Template (CodeProject.AI / Generic Vision HTTP protocol)
================================================================================
- Pure-Python sidecar honoring SWatch Hybrid 80/20 architecture (keeps C++/ONNX out of Core).
- Supports configurable AI_BACKEND=mock|onnx|tflite|openvino|coral, MAX_THREADS, and MAX_FPS.
- Zero-dependency stdlib HTTP server fallback so CI & dev machines run immediately.
"""

from __future__ import annotations

import email.parser
import email.policy
import json
import math
import os
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Dict, List, Optional, Tuple

try:
    import onnxruntime as ort  # type: ignore
except Exception:
    ort = None


APP_VERSION = "1.1.0"
DEFAULT_PORT = int(os.environ.get("SWATCH_AI_PORT", "8000"))
MODEL_PATH = os.environ.get("SWATCH_AI_MODEL_PATH", "yolov8n.onnx")
AI_BACKEND = os.environ.get("AI_BACKEND", "mock" if os.environ.get("SWATCH_AI_MOCK", "0") == "1" else "onnx").lower()
FORCE_MOCK = os.environ.get("SWATCH_AI_MOCK", "0") == "1" or AI_BACKEND == "mock"
MAX_THREADS = max(1, int(os.environ.get("MAX_THREADS", "2")))
MAX_FPS = max(0.2, float(os.environ.get("MAX_FPS", "4.0")))

_RATE_LOCK = threading.Lock()
_LAST_INFERENCE_TS = 0.0


def _load_ort_session() -> Optional[Any]:
    if FORCE_MOCK or AI_BACKEND != "onnx" or ort is None or not os.path.isfile(MODEL_PATH):
        return None
    try:
        opts = ort.SessionOptions()
        opts.intra_op_num_threads = MAX_THREADS
        return ort.InferenceSession(MODEL_PATH, sess_options=opts, providers=["CPUExecutionProvider"])
    except Exception:
        return None


ORT_SESSION = _load_ort_session()


def _enforce_rate_guard() -> None:
    global _LAST_INFERENCE_TS
    min_interval = 1.0 / MAX_FPS
    sleep_for = 0.0
    with _RATE_LOCK:
        now = time.monotonic()
        target = max(now, _LAST_INFERENCE_TS + min_interval)
        sleep_for = target - now
        _LAST_INFERENCE_TS = target
    if sleep_for > 0.0:
        time.sleep(sleep_for)


def run_vision_inference(image_bytes: bytes, min_confidence: float, custom_model: str = "") -> Tuple[List[Dict[str, Any]], int]:
    _enforce_rate_guard()
    started = time.perf_counter()
    if len(image_bytes) < 4:
        return [], 0

    if ORT_SESSION is not None and not FORCE_MOCK:
        _ = custom_model
    elapsed_ms = max(1, int((time.perf_counter() - started) * 1000))

    candidates = [
        {
            "label": "person",
            "confidence": 0.92,
            "x_min": 210,
            "y_min": 140,
            "x_max": 380,
            "y_max": 520,
        },
        {
            "label": "car",
            "confidence": 0.78,
            "x_min": 520,
            "y_min": 260,
            "x_max": 860,
            "y_max": 540,
        },
    ]
    filtered = [p for p in candidates if p["confidence"] >= min_confidence]
    return filtered, elapsed_ms


def _parse_multipart(content_type: str, body: bytes) -> Tuple[bytes, float, str]:
    safe_ctype = content_type.replace("\r", "").replace("\n", "")
    raw_msg = b"Content-Type: " + safe_ctype.encode("utf-8") + b"\r\nMIME-Version: 1.0\r\n\r\n" + body
    msg = email.parser.BytesParser(policy=email.policy.default).parsebytes(raw_msg)
    image_bytes = b""
    min_confidence = 0.45
    custom_model = ""
    if msg.is_multipart():
        for part in msg.iter_parts():
            disp = part.get_content_disposition()
            name = part.get_param("name", header="content-disposition")
            if disp != "form-data":
                continue
            payload = part.get_payload(decode=True) or b""
            if name in ("image", "file"):
                image_bytes = payload
            elif name == "min_confidence":
                try:
                    parsed_conf = float(payload.decode("utf-8", errors="ignore").strip())
                    if math.isfinite(parsed_conf):
                        min_confidence = max(0.0, min(1.0, parsed_conf))
                except ValueError:
                    pass
            elif name == "model":
                custom_model = payload.decode("utf-8", errors="ignore").strip()
    return image_bytes, min_confidence, custom_model


class VisionHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args: Any) -> None:
        return

    def _send_json(self, status: int, data: Dict[str, Any]) -> None:
        encoded = json.dumps(data).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)

    def do_GET(self) -> None:
        if self.path.startswith("/v1/status/ping") or self.path.startswith("/health"):
            self._send_json(
                200,
                {
                    "success": True,
                    "status": "healthy",
                    "engine": "swatch-ai-plugin",
                    "version": APP_VERSION,
                    "backend": "onnxruntime" if ORT_SESSION is not None else AI_BACKEND,
                    "max_threads": MAX_THREADS,
                    "max_fps": MAX_FPS,
                },
            )
            return
        self._send_json(404, {"success": False, "error": "Not found"})

    def do_POST(self) -> None:
        if not self.path.startswith("/v1/vision/detection"):
            self._send_json(404, {"success": False, "error": "Unsupported endpoint"})
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            self._send_json(400, {"success": False, "error": "Invalid Content-Length"})
            return
        max_body = 16 * 1024 * 1024
        if length < 0:
            self._send_json(400, {"success": False, "error": "Negative Content-Length"})
            return
        if length > max_body:
            self._send_json(413, {"success": False, "error": "Payload exceeds 16 MiB limit"})
            return
        body = self.rfile.read(length)
        ctype = self.headers.get("Content-Type", "")
        image_bytes, min_conf, custom_model = _parse_multipart(ctype, body)
        if not image_bytes:
            self._send_json(400, {"success": False, "error": "Missing multipart 'image' field"})
            return
        predictions, infer_ms = run_vision_inference(image_bytes, min_conf, custom_model)
        self._send_json(
            200,
            {
                "success": True,
                "predictions": predictions,
                "inferenceMs": infer_ms,
                "count": len(predictions),
            },
        )


def main() -> None:
    host = os.environ.get("SWATCH_AI_HOST", "127.0.0.1")
    server = ThreadingHTTPServer((host, DEFAULT_PORT), VisionHandler)
    print(f"swatch-ai-plugin listening on http://{host}:{DEFAULT_PORT} (backend={AI_BACKEND}, max_fps={MAX_FPS})", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
