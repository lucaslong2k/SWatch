export function supportsMse() {
  return typeof window !== 'undefined' && typeof window.MediaSource !== 'undefined';
}

export function canPlayHevcVideo(width = 1920, height = 1080) {
  if (typeof window === 'undefined') return false;
  const isHighRes = Number(width) > 1920 || Number(height) > 1080;
  const candidates = isHighRes
    ? [
        'video/mp4; codecs="hvc1.1.6.L150.B0"',
        'video/mp4; codecs="hev1.1.6.L150.B0"',
        'video/mp4; codecs="hvc1.1.6.L120.B0"',
      ]
    : [
        'video/mp4; codecs="hvc1.1.6.L93.B0"',
        'video/mp4; codecs="hev1.1.6.L93.B0"',
        'video/mp4; codecs="hvc1.1.6.L120.B0"',
      ];
  try {
    if (typeof document !== 'undefined') {
      const el = document.createElement('video');
      if (typeof el.canPlayType === 'function') {
        for (const mime of candidates) {
          const res = el.canPlayType(mime);
          if (res === 'probably' || res === 'maybe') {
            return true;
          }
        }
      }
    }
    if (supportsMse() && typeof window.MediaSource.isTypeSupported === 'function') {
      return candidates.some((m) => window.MediaSource.isTypeSupported(m));
    }
  } catch {
    return false;
  }
  return false;
}

export function supportsHevcMse() {
  if (!supportsMse()) return false;
  const candidates = [
    'video/mp4; codecs="hvc1.1.6.L93.B0"',
    'video/mp4; codecs="hev1.1.6.L93.B0"',
    'video/mp4; codecs="hvc1.1.6.L120.B0"',
    'video/mp4; codecs="hvc1.2.4.L120.B0"',
  ];
  return candidates.some((m) => window.MediaSource.isTypeSupported(m));
}

export function supportsFlacInMp4() {
  if (typeof window === 'undefined') return true;
  const codecs = [
    'video/mp4; codecs="avc1.4d401f, flac"',
    'video/mp4; codecs="avc1.4d401f, fLaC"',
    'audio/mp4; codecs="flac"',
    'audio/mp4; codecs="fLaC"',
  ];
  try {
    if (typeof document !== 'undefined') {
      const el = document.createElement('video');
      if (typeof el.canPlayType === 'function') {
        for (const mime of codecs) {
          const res = el.canPlayType(mime);
          if (res === 'probably' || res === 'maybe') {
            return true;
          }
        }
      }
    }
    if (
      typeof window.MediaSource !== 'undefined' &&
      typeof window.MediaSource.isTypeSupported === 'function'
    ) {
      return codecs.some((mime) => window.MediaSource.isTypeSupported(mime));
    }
  } catch {
    return false;
  }
  return false;
}

export function isG711AudioCodec(audioCodec) {
  if (!audioCodec) return false;
  const norm = String(audioCodec).toLowerCase();
  return norm === 'pcma' || norm === 'pcmu' || norm === 'alaw' || norm === 'ulaw';
}

export function getMseMimeForCodec(videoCodec = 'h264', audioCodec = null) {
  const vNorm = String(videoCodec || 'h264').toLowerCase();
  const vPart = vNorm === 'h265' || vNorm === 'hevc' ? 'hvc1.1.6.L93.B0' : 'avc1.4d401f';

  let aPart = null;
  if (audioCodec && !isG711AudioCodec(audioCodec)) {
    const aNorm = String(audioCodec).toLowerCase();
    if (aNorm === 'aac') aPart = 'mp4a.40.2';
    else if (aNorm === 'opus') aPart = 'opus';
  }

  return aPart
    ? `video/mp4; codecs="${vPart}, ${aPart}"`
    : `video/mp4; codecs="${vPart}"`;
}

export function decideLiveStreamMode({
  preferredStream = 'main',
  videoCodec = 'h264',
  hasSubStream = false,
}) {
  if (!supportsMse()) {
    return { mode: 'snapshot', stream: preferredStream, fallbackReason: 'no_mse' };
  }
  const vNorm = String(videoCodec || '').toLowerCase();
  if ((vNorm === 'h265' || vNorm === 'hevc') && !supportsHevcMse()) {
    if (preferredStream === 'main' && hasSubStream) {
      return { mode: 'mse', stream: 'sub', fallbackReason: 'hevc_sub_fallback' };
    }
    return { mode: 'snapshot', stream: preferredStream, fallbackReason: 'hevc_unsupported' };
  }
  return { mode: 'mse', stream: preferredStream, fallbackReason: null };
}
