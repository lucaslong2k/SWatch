export function toLocalDateStr(ms) {
  const d = new Date(ms);
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, '0');
  const day = String(d.getDate()).padStart(2, '0');
  return `${y}-${m}-${day}`;
}

export function dayBoundsMs(dateStr) {
  const [y, m, d] = dateStr.split('-').map(Number);
  const start = new Date(y, (m || 1) - 1, d || 1, 0, 0, 0, 0).getTime();
  return [start, start + 86_400_000];
}

export function msToTimeInput(ms) {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}:${String(d.getSeconds()).padStart(2, '0')}`;
}

export function applyClockOnDay(dateStr, hms) {
  const [hh, mm, ss] = hms.split(':').map((n) => Number(n) || 0);
  const [y, m, d] = dateStr.split('-').map(Number);
  return new Date(y, (m || 1) - 1, d || 1, hh, mm, ss, 0).getTime();
}

export function resolvePlayRangeForTs(bands, tsMs, dayEnd) {
  if (!Array.isArray(bands) || bands.length === 0) {
    return null;
  }
  const matchingBand = bands.find((b) => tsMs >= b.start_ms && tsMs <= b.end_ms);
  if (matchingBand) {
    const maxStart = Math.max(matchingBand.start_ms, matchingBand.end_ms - 1_000);
    const from = Math.max(matchingBand.start_ms, Math.min(tsMs, maxStart));
    const to = Math.max(from + 2_000, Math.min(dayEnd, matchingBand.end_ms, from + 600_000));
    return { from, to };
  }
  const targetBand = bands.find((b) => b.start_ms >= tsMs) || bands[bands.length - 1];
  const from = targetBand.start_ms;
  const to = Math.max(from + 2_000, Math.min(dayEnd, targetBand.end_ms, from + 600_000));
  return { from, to };
}

export function attemptUnmutedVideoPlay(videoEl, optsOrSetter, speedArg = 1) {
  if (!videoEl) return;
  const isOpts = optsOrSetter && typeof optsOrSetter === 'object';
  const setter = isOpts ? optsOrSetter.onMutedFallback : optsOrSetter;
  const speed = isOpts ? optsOrSetter.speed : speedArg;
  const notifyMuted = typeof setter === 'function' ? setter : () => {};

  if (typeof speed === 'number' && Number.isFinite(speed)) {
    videoEl.playbackRate = speed;
  }
  videoEl.muted = false;
  videoEl.volume = 1.0;
  const p = videoEl.play?.();
  if (p && typeof p.catch === 'function') {
    p.then(() => {
      notifyMuted(false);
    }).catch(() => {
      videoEl.muted = true;
      notifyMuted(true);
      videoEl.play?.().catch(() => {});
    });
  }
}

export function unmuteVideoElement(videoEl, setAutoplayMuted, companionAudioEl = null) {
  if (!videoEl) return;
  const notifyMuted = typeof setAutoplayMuted === 'function' ? setAutoplayMuted : () => {};
  videoEl.muted = false;
  videoEl.volume = 1.0;
  notifyMuted(false);
  videoEl.play?.().catch(() => {});
  if (companionAudioEl) {
    companionAudioEl.muted = false;
    companionAudioEl.volume = 1.0;
    companionAudioEl.currentTime = videoEl.currentTime || 0;
    companionAudioEl.play?.().catch(() => {});
  }
}

export function syncCompanionAudio(audioEl, videoEl, action, fallbackSpeed = 1) {
  if (!audioEl || !videoEl) return;
  if (action === 'play') {
    if (Math.abs((audioEl.currentTime || 0) - (videoEl.currentTime || 0)) > 0.2) {
      audioEl.currentTime = videoEl.currentTime || 0;
    }
    audioEl.playbackRate = videoEl.playbackRate || fallbackSpeed;
    audioEl.muted = videoEl.muted;
    audioEl.volume = videoEl.volume;
    audioEl.play?.().catch(() => {});
  } else if (action === 'pause') {
    audioEl.pause?.();
  } else if (action === 'seek') {
    audioEl.currentTime = videoEl.currentTime || 0;
  } else if (action === 'volume') {
    audioEl.muted = videoEl.muted;
    audioEl.volume = videoEl.volume;
  } else if (action === 'rate') {
    audioEl.playbackRate = videoEl.playbackRate || fallbackSpeed;
  }
}

export async function probePlaybackVideoError({
  failedUrl,
  errorCode,
  hevcMayBeUnsupported = false,
  isCurrentUrl = () => true,
  translate,
  fetchImpl = typeof fetch === 'function' ? fetch : null,
}) {
  if (hevcMayBeUnsupported) {
    return translate('playbackHevcUnsupportedHint');
  }
  if (failedUrl && fetchImpl) {
    try {
      const resp = await fetchImpl(failedUrl, {
        headers: { Range: 'bytes=0-63' },
        credentials: 'include',
      });
      if (!isCurrentUrl()) return null;
      if (resp.status === 404) {
        return translate('playbackSegmentMissingHint');
      }
      const codecHeader = (resp.headers.get('X-SWatch-Video-Codec') || '').toLowerCase();
      if (codecHeader === 'h265' || codecHeader === 'hevc') {
        return translate('playbackHevcUnsupportedHint');
      }
    } catch {
      if (!isCurrentUrl()) return null;
    }
  }
  return translate('playbackDecodeErrorHint', {
    code: `MEDIA_ERR_${errorCode || 'DECODE'}`,
  });
}
