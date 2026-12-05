import { pushToast } from '../state/appStore.js';

function triggerBlobDownload(blob, filename) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/**
 * Downloads a JPEG snapshot from `/api/v1/streams/:id/snapshot.jpg`.
 * If the camera lacks a backend snapshot/MJPEG endpoint (404), falls back to capturing
 * the live decoded `<video>` frame onto an offscreen canvas; otherwise shows a clean toast.
 */
export async function downloadCameraSnapshot(cameraId, videoEl, fallbackErrorMsg) {
  const filename = `swatch_cam${cameraId}_snapshot.jpg`;
  try {
    const resp = await fetch(`/api/v1/streams/${cameraId}/snapshot.jpg`, {
      credentials: 'include',
    });
    const ctype = (resp.headers.get('content-type') || '').toLowerCase();
    if (resp.ok && ctype.startsWith('image/')) {
      const blob = await resp.blob();
      triggerBlobDownload(blob, filename);
      return;
    }

    // Fallback: capture current frame from playing <video> element
    if (videoEl && videoEl.readyState >= 2 && videoEl.videoWidth > 0 && videoEl.videoHeight > 0) {
      const canvas = document.createElement('canvas');
      canvas.width = videoEl.videoWidth;
      canvas.height = videoEl.videoHeight;
      const ctx = canvas.getContext('2d');
      if (ctx) {
        ctx.drawImage(videoEl, 0, 0, canvas.width, canvas.height);
        const blob = await new Promise((resolve) => canvas.toBlob(resolve, 'image/jpeg', 0.92));
        if (blob) {
          triggerBlobDownload(blob, filename);
          return;
        }
      }
    }

    let serverMsg = '';
    try {
      const json = await resp.json();
      serverMsg = json?.message || '';
    } catch {
      // ignore non-json error body
    }
    pushToast(serverMsg || fallbackErrorMsg || `HTTP ${resp.status}`, 'error');
  } catch (err) {
    pushToast(err?.message || fallbackErrorMsg || 'Snapshot failed', 'error');
  }
}
