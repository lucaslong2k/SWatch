import { useEffect, useRef, useState } from 'preact/hooks';
import { kioskMode, locale } from '../state/appStore.js';
import { translate } from '../utils/i18n.js';
import { decideLiveStreamMode, supportsHevcMse } from '../utils/mseCapabilities.js';
import { downloadCameraSnapshot } from '../utils/snapshotHelper.js';
import { buildWsUrl } from '../utils/wsClient.js';
import { enterFullscreen, watchFullscreenExit } from '../utils/fullscreen.js';
import { PushToTalkButton } from './PushToTalkButton.jsx';

const HIDDEN_TAB_SLEEP_MS = 10_000;
const MIN_REBUILD_COOLDOWN_MS = 1_500;
const MAX_REBUILD_COOLDOWN_MS = 12_000;
const HEALTHY_PLAYBACK_RESET_MS = 10_000;

function getSavedStream(cam, fallbackStream) {
  if (typeof window === 'undefined' || !cam?.id) {
    return cam?.sub_rtsp_url ? 'sub' : 'main';
  }
  const saved = window.sessionStorage.getItem(`swatch_live_stream_${cam.id}`);
  if (saved === 'main') return 'main';
  if (saved === 'sub' && cam.sub_rtsp_url) return 'sub';
  if (fallbackStream === 'main') return 'main';
  return cam.sub_rtsp_url ? 'sub' : 'main';
}

export function MseVideoPlayer({
  camera,
  stream = 'sub',
  streamSeq = 0,
  muted = true,
  onToggleMute,
  onExpand,
  onOpenPtz,
  compact = false,
}) {
  const t = (k) => translate(locale.value, k);
  const videoRef = useRef(null);
  const rootRef = useRef(null);
  const handleFullscreen = async () => {
    watchFullscreenExit();
    const entered = await enterFullscreen(rootRef.current);
    if (!entered) onExpand?.(camera.id);
  };

  const initialStream = getSavedStream(camera, stream);
  const runtimeCodecForStream = (targetStream) =>
    targetStream === (camera.record_stream || 'main')
      ? camera.runtime?.video_codec || camera.video_codec || null
      : null;

  const [activeStream, setActiveStream] = useState(() => initialStream);
  const [playerMode, setPlayerMode] = useState(() =>
    decideLiveStreamMode({
      preferredStream: initialStream,
      videoCodec: runtimeCodecForStream(initialStream),
      hasSubStream: !!camera.sub_rtsp_url,
    }).mode,
  );
  const [fallbackNotice, setFallbackNotice] = useState(null);
  const [metaInfo, setMetaInfo] = useState({
    videoCodec: camera.runtime?.video_codec || camera.video_codec || null,
    audioCodec: camera.runtime?.audio_codec || camera.audio_codec || null,
    audioMode: 'none',
    audioSampleRate: 8000,
    audioChannels: 1,
    actualStream: initialStream,
    width: camera.runtime?.width || camera.width || 0,
    height: camera.runtime?.height || camera.height || 0,
    fps: camera.runtime?.fps || camera.fps || 0,
  });
  const [connected, setConnected] = useState(false);
  const [mseSessionSeq, setMseSessionSeq] = useState(0);
  const [pcmSampleRateLabel, setPcmSampleRateLabel] = useState(8000);
  const [snapTick, setSnapTick] = useState(Date.now());
  const [snapshotUnavailable, setSnapshotUnavailable] = useState(false);
  const [tabSleeping, setTabSleeping] = useState(false);

  // Auto-sleep live MSE & PCM streams after 10s when tab is hidden (exempt when Kiosk mode is active)
  useEffect(() => {
    if (typeof document === 'undefined') return undefined;
    let sleepTimer = null;

    const syncVisibilitySleep = () => {
      if (sleepTimer) {
        clearTimeout(sleepTimer);
        sleepTimer = null;
      }
      if (kioskMode.value || !document.hidden) {
        setTabSleeping(false);
        return;
      }
      sleepTimer = setTimeout(() => {
        sleepTimer = null;
        if (document.hidden && !kioskMode.value) {
          setTabSleeping(true);
        }
      }, HIDDEN_TAB_SLEEP_MS);
    };

    syncVisibilitySleep();
    document.addEventListener('visibilitychange', syncVisibilitySleep);
    return () => {
      if (sleepTimer) clearTimeout(sleepTimer);
      document.removeEventListener('visibilitychange', syncVisibilitySleep);
    };
  }, [kioskMode.value]);

  useEffect(() => {
    if (connected) return;
    if (camera.runtime?.video_codec || camera.runtime?.width) {
      setMetaInfo((prev) => ({
        ...prev,
        videoCodec: camera.runtime?.video_codec || prev.videoCodec,
        audioCodec: camera.runtime?.audio_codec ?? prev.audioCodec,
        width: camera.runtime?.width || prev.width,
        height: camera.runtime?.height || prev.height,
        fps: camera.runtime?.fps || prev.fps,
      }));
    }
  }, [
    connected,
    camera.runtime?.video_codec,
    camera.runtime?.audio_codec,
    camera.runtime?.width,
    camera.runtime?.height,
    camera.runtime?.fps,
  ]);

  useEffect(() => {
    const chosen =
      streamSeq > 0
        ? stream === 'main' || !camera.sub_rtsp_url
          ? 'main'
          : 'sub'
        : getSavedStream(camera, stream);
    if (streamSeq > 0 && typeof window !== 'undefined') {
      window.sessionStorage.setItem(`swatch_live_stream_${camera.id}`, chosen);
    }
    const decision = decideLiveStreamMode({
      preferredStream: chosen,
      videoCodec: runtimeCodecForStream(chosen),
      hasSubStream: !!camera.sub_rtsp_url,
    });
    setActiveStream(decision.stream);
    setPlayerMode(decision.mode);
    setSnapshotUnavailable(false);
    setFallbackNotice(decision.fallbackReason ? t('hevcUnsupportedFallback') : null);
  }, [camera.id, streamSeq, camera.sub_rtsp_url]);

  const handleToggleStream = () => {
    if (!camera.sub_rtsp_url) return;
    const next = activeStream === 'sub' ? 'main' : 'sub';
    if (typeof window !== 'undefined') {
      window.sessionStorage.setItem(`swatch_live_stream_${camera.id}`, next);
    }
    setActiveStream(next);
  };

  // Resilient MSE WebSocket 1-to-N pipeline (smooth playbackRate live chase, hidden-tab sleep,
  // evict-before-rebuild QuotaExceeded recovery & escalating cooldown anti-death-spiral)
  useEffect(() => {
    if (playerMode !== 'mse' || tabSleeping) {
      setConnected(false);
      return undefined;
    }
    const videoEl = videoRef.current;
    if (!videoEl || typeof window.MediaSource === 'undefined') {
      setPlayerMode('snapshot');
      return undefined;
    }

    let cancelled = false;
    let ms = null;
    let objectUrl = null;
    let sourceBuffer = null;
    let currentMime = '';
    let queue = [];
    let ws = null;
    let reconnectTimer = null;
    let healthyResetTimer = null;
    let reconnectAttempt = 0;
    let rebuildCount = 0;
    let lastRebuildAtMs = 0;
    let rebuildPending = false;

    const resetPlaybackRate = () => {
      if (videoEl && videoEl.playbackRate !== 1.0) {
        videoEl.playbackRate = 1.0;
      }
    };

    const onSourceBufferUpdateEnd = () => {
      trimAndChaseLive();
      drainQueue();
    };

    const onSourceBufferError = () => {
      rebuildPipeline();
    };

    const cleanupMediaSource = () => {
      if (sourceBuffer) {
        sourceBuffer.removeEventListener('updateend', onSourceBufferUpdateEnd);
        sourceBuffer.removeEventListener('error', onSourceBufferError);
        sourceBuffer = null;
      }
      currentMime = '';
      queue = [];
      if (ms) {
        ms.removeEventListener('sourceopen', onSourceOpen);
        try {
          if (ms.readyState === 'open') {
            ms.endOfStream();
          }
        } catch {
          // ignore endOfStream errors during teardown
        }
        ms = null;
      }
      if (objectUrl) {
        URL.revokeObjectURL(objectUrl);
        objectUrl = null;
      }
    };

    const scheduleReconnect = () => {
      if (cancelled || rebuildPending) return;
      if (reconnectTimer) clearTimeout(reconnectTimer);
      const delay = Math.min(8000, 1000 * Math.pow(2, Math.min(reconnectAttempt, 3)));
      reconnectAttempt += 1;
      reconnectTimer = setTimeout(() => {
        if (!cancelled) {
          initMediaSourceAndConnect();
        }
      }, delay);
    };

    const tryEvictPlayedBuffer = () => {
      if (!videoEl || !sourceBuffer || sourceBuffer.updating || videoEl.buffered.length === 0) {
        return false;
      }
      try {
        const start = videoEl.buffered.start(0);
        const end = videoEl.buffered.end(videoEl.buffered.length - 1);
        const cutTo = Math.min(videoEl.currentTime - 0.5, end - 2.0);
        if (cutTo > start + 0.25) {
          sourceBuffer.remove(start, cutTo);
          return true;
        }
      } catch {
        return false;
      }
      return false;
    };

    const rebuildPipeline = () => {
      if (cancelled || rebuildPending) return;
      rebuildPending = true;
      if (healthyResetTimer) {
        clearTimeout(healthyResetTimer);
        healthyResetTimer = null;
      }
      resetPlaybackRate();
      try {
        if (ws) {
          ws.onclose = null;
          ws.onerror = null;
          ws.onmessage = null;
          ws.close();
          ws = null;
        }
      } catch {
        // ignore close error
      }
      setConnected(false);

      const backoff = Math.min(
        MAX_REBUILD_COOLDOWN_MS,
        Math.round(MIN_REBUILD_COOLDOWN_MS * Math.pow(1.8, Math.min(rebuildCount, 4))),
      );
      const elapsed = Date.now() - lastRebuildAtMs;
      const waitMs = Math.max(backoff, MIN_REBUILD_COOLDOWN_MS - elapsed);
      rebuildCount += 1;
      lastRebuildAtMs = Date.now();

      if (reconnectTimer) clearTimeout(reconnectTimer);
      reconnectTimer = setTimeout(() => {
        rebuildPending = false;
        if (!cancelled) {
          initMediaSourceAndConnect();
        }
      }, waitMs);
    };

    const drainQueue = () => {
      if (!sourceBuffer || sourceBuffer.updating || queue.length === 0) return;
      if (!ms || ms.readyState !== 'open') return;
      const item = queue.shift();
      if (!item) return;

      if (item.kind === 'changeType') {
        try {
          if (typeof sourceBuffer.changeType === 'function') {
            sourceBuffer.changeType(item.mime);
            currentMime = item.mime;
            drainQueue();
            return;
          }
        } catch {
          rebuildPipeline();
          return;
        }
        rebuildPipeline();
        return;
      }

      try {
        sourceBuffer.appendBuffer(item.data);
      } catch (err) {
        if (err && err.name === 'QuotaExceededError') {
          queue.unshift(item);
          if (tryEvictPlayedBuffer()) {
            return;
          }
        } else if (tryEvictPlayedBuffer()) {
          return;
        }
        rebuildPipeline();
      }
    };

    const trimAndChaseLive = () => {
      if (!videoEl || !sourceBuffer || sourceBuffer.updating) return;
      if (videoEl.buffered.length === 0) return;
      const end = videoEl.buffered.end(videoEl.buffered.length - 1);
      const start = videoEl.buffered.start(0);
      const lag = end - videoEl.currentTime;

      if (lag > 4.0) {
        videoEl.currentTime = Math.max(start, end - 0.25);
        resetPlaybackRate();
      } else if (lag >= 2.2) {
        if (Math.abs(videoEl.playbackRate - 1.15) > 0.01) {
          videoEl.playbackRate = 1.15;
        }
      } else if (lag >= 1.0) {
        if (Math.abs(videoEl.playbackRate - 1.1) > 0.01) {
          videoEl.playbackRate = 1.1;
        }
      } else if (lag < 0.45 && videoEl.playbackRate !== 1.0) {
        videoEl.playbackRate = 1.0;
      }

      if (end - start > 10 && videoEl.currentTime - start > 5 && !sourceBuffer.updating) {
        try {
          const trimTo = Math.max(start + 0.5, videoEl.currentTime - 3.5);
          if (trimTo > start) {
            sourceBuffer.remove(start, trimTo);
          }
        } catch {
          // ignore remove range errors while seeking
        }
      }
    };

    const handleControl = (msg) => {
      if (msg.type === 'init') {
        const rate = Number(msg.audio_sample_rate) || 8000;
        const ch = Number(msg.audio_channels) || 1;
        setPcmSampleRateLabel(rate);
        setMetaInfo({
          videoCodec: msg.video_codec || 'h264',
          audioCodec: msg.audio_codec || null,
          audioMode: msg.audio_mode || 'none',
          audioSampleRate: rate,
          audioChannels: ch,
          actualStream: msg.stream || activeStream,
          width: msg.width || 0,
          height: msg.height || 0,
          fps: msg.fps || 0,
        });

        const canPlayMse =
          window.MediaSource.isTypeSupported(msg.mime) ||
          (msg.video_codec === 'h265' && supportsHevcMse());
        if (!canPlayMse) {
          if (activeStream === 'main' && camera.sub_rtsp_url) {
            setActiveStream('sub');
            setFallbackNotice(t('hevcUnsupportedFallback'));
          } else if (videoEl.canPlayType('application/vnd.apple.mpegurl')) {
            setPlayerMode('hls');
            setFallbackNotice(t('useHlsFallback'));
          } else {
            setPlayerMode('snapshot');
            setFallbackNotice(t('hevcUnsupportedFallback'));
          }
          ws?.close();
          return;
        }

        if (ms && ms.readyState === 'open') {
          if (!sourceBuffer) {
            try {
              sourceBuffer = ms.addSourceBuffer(msg.mime);
              currentMime = msg.mime;
              sourceBuffer.mode = 'segments';
              sourceBuffer.addEventListener('updateend', onSourceBufferUpdateEnd);
              sourceBuffer.addEventListener('error', onSourceBufferError);
            } catch {
              setPlayerMode('snapshot');
              ws?.close();
            }
          } else if (msg.mime && msg.mime !== currentMime) {
            queue.push({ kind: 'changeType', mime: msg.mime });
            drainQueue();
          }
        }
      }
    };

    const openWs = () => {
      if (cancelled) return;
      setConnected(false);
      ws = new WebSocket(buildWsUrl(`/api/v1/streams/${camera.id}/mse?stream=${activeStream}`));
      ws.binaryType = 'arraybuffer';
      ws.onopen = () => {
        if (!cancelled) {
          reconnectAttempt = 0;
          resetPlaybackRate();
          if (healthyResetTimer) clearTimeout(healthyResetTimer);
          healthyResetTimer = setTimeout(() => {
            rebuildCount = 0;
          }, HEALTHY_PLAYBACK_RESET_MS);
          setConnected(true);
          setMseSessionSeq((s) => s + 1);
        }
      };
      ws.onmessage = (ev) => {
        if (cancelled || rebuildPending) return;
        if (typeof ev.data === 'string') {
          try {
            handleControl(JSON.parse(ev.data));
          } catch {
            // ignore non-json
          }
          return;
        }
        // Evict already-played buffer before considering a full pipeline rebuild
        if (queue.length > 24) {
          const evicted = tryEvictPlayedBuffer();
          if (!evicted || queue.length > 36) {
            rebuildPipeline();
            return;
          }
        }
        queue.push({ kind: 'data', data: new Uint8Array(ev.data) });
        drainQueue();
      };
      ws.onerror = () => ws?.close();
      ws.onclose = () => {
        if (!cancelled) {
          setConnected(false);
          scheduleReconnect();
        }
      };
    };

    const onSourceOpen = () => {
      openWs();
    };

    const onVideoError = () => {
      if (!cancelled && videoEl.error) {
        rebuildPipeline();
      }
    };

    const initMediaSourceAndConnect = () => {
      resetPlaybackRate();
      cleanupMediaSource();
      ms = new window.MediaSource();
      objectUrl = URL.createObjectURL(ms);
      ms.addEventListener('sourceopen', onSourceOpen);
      videoEl.src = objectUrl;
      videoEl.play?.().catch(() => {});
    };

    videoEl.addEventListener('error', onVideoError);
    initMediaSourceAndConnect();

    return () => {
      cancelled = true;
      if (reconnectTimer) clearTimeout(reconnectTimer);
      if (healthyResetTimer) clearTimeout(healthyResetTimer);
      videoEl.removeEventListener('error', onVideoError);
      resetPlaybackRate();
      try {
        if (ws) {
          ws.onopen = null;
          ws.onmessage = null;
          ws.onclose = null;
          ws.onerror = null;
          ws.close();
          ws = null;
        }
      } catch {
        // ignore
      }
      cleanupMediaSource();
      if (videoEl) {
        videoEl.removeAttribute('src');
        videoEl.load();
      }
    };
  }, [camera.id, activeStream, playerMode, tabSleeping]);

  // Resilient isolated WebAudio PCM16 player for G.711 (PCMA / PCMU) cameras
  // Supports dynamic sample rates (8kHz/16kHz+), auto-reconnect backoff, AudioContext resume,
  // 80ms frame coalescing, and bounded drift clamping (<= 320ms).
  useEffect(() => {
    if (tabSleeping || muted || playerMode !== 'mse' || metaInfo.audioMode !== 'separated_pcm') {
      return undefined;
    }
    const AudioCtx = window.AudioContext || window.webkitAudioContext;
    if (!AudioCtx) return undefined;

    let cancelled = false;
    const ctx = new AudioCtx({ latencyHint: 'interactive' });
    let nextPlayAt = ctx.currentTime + 0.06;
    let sampleRate = metaInfo.audioSampleRate || 8000;
    let channels = Math.max(1, metaInfo.audioChannels || 1);
    let ws = null;
    let reconnectTimer = null;
    let flushTimer = null;
    let reconnectAttempt = 0;
    let stagedChunks = [];
    let stagedSamplesTotal = 0;

    const ensureRunning = () => {
      if (!cancelled && ctx.state === 'suspended') {
        ctx.resume().catch(() => {});
      }
    };

    const flushStagedPcm = () => {
      if (flushTimer) {
        clearTimeout(flushTimer);
        flushTimer = null;
      }
      if (cancelled || stagedSamplesTotal === 0) return;

      const chCount = Math.max(1, channels);
      const merged = new Int16Array(stagedSamplesTotal);
      let offset = 0;
      for (const chunk of stagedChunks) {
        merged.set(chunk, offset);
        offset += chunk.length;
      }
      stagedChunks = [];
      stagedSamplesTotal = 0;

      const frames = Math.floor(merged.length / chCount);
      if (frames <= 0) return;

      ensureRunning();
      const buf = ctx.createBuffer(chCount, frames, Math.max(8000, sampleRate));
      if (chCount === 1) {
        const ch0 = buf.getChannelData(0);
        for (let i = 0; i < frames; i += 1) {
          ch0[i] = merged[i] / 32768;
        }
      } else {
        for (let c = 0; c < chCount; c += 1) {
          const out = buf.getChannelData(c);
          for (let i = 0; i < frames; i += 1) {
            out[i] = merged[i * chCount + c] / 32768;
          }
        }
      }

      const src = ctx.createBufferSource();
      src.buffer = buf;
      src.connect(ctx.destination);
      const now = ctx.currentTime;
      if (nextPlayAt < now + 0.015 || nextPlayAt - now > 0.32) {
        nextPlayAt = now + 0.06;
      }
      src.start(nextPlayAt);
      nextPlayAt += buf.duration;
    };

    const openAudioWs = () => {
      if (cancelled) return;
      ws = new WebSocket(
        buildWsUrl(`/api/v1/streams/${camera.id}/audio-pcm?stream=${activeStream}`),
      );
      ws.binaryType = 'arraybuffer';
      ws.onopen = () => {
        reconnectAttempt = 0;
        nextPlayAt = ctx.currentTime + 0.06;
        ensureRunning();
      };
      ws.onmessage = (ev) => {
        if (cancelled) return;
        if (typeof ev.data === 'string') {
          try {
            const cfg = JSON.parse(ev.data);
            const nextRate = Number(cfg.sample_rate) || sampleRate;
            const nextCh = Math.max(1, Number(cfg.channels) || channels);
            if (nextRate !== sampleRate || nextCh !== channels) {
              flushStagedPcm();
              sampleRate = nextRate;
              channels = nextCh;
              setPcmSampleRateLabel(nextRate);
              nextPlayAt = ctx.currentTime + 0.06;
            }
          } catch {
            // ignore non-json
          }
          return;
        }
        const int16 = new Int16Array(ev.data);
        if (int16.length === 0) return;

        stagedChunks.push(int16);
        stagedSamplesTotal += int16.length;

        const targetSamples = Math.max(128, Math.floor(sampleRate * 0.08)) * Math.max(1, channels);
        if (stagedSamplesTotal >= targetSamples) {
          flushStagedPcm();
        } else if (!flushTimer) {
          flushTimer = setTimeout(flushStagedPcm, 90);
        }
      };
      ws.onerror = () => ws?.close();
      ws.onclose = () => {
        flushStagedPcm();
        if (!cancelled) {
          const delay = Math.min(8000, 1000 * Math.pow(2, Math.min(reconnectAttempt, 3)));
          reconnectAttempt += 1;
          reconnectTimer = setTimeout(openAudioWs, delay);
        }
      };
    };

    const onVisibilityChange = () => {
      if (!document.hidden && !cancelled) {
        ensureRunning();
        nextPlayAt = ctx.currentTime + 0.06;
      }
    };
    const onUserInteract = () => ensureRunning();

    document.addEventListener('visibilitychange', onVisibilityChange);
    window.addEventListener('pointerdown', onUserInteract);
    window.addEventListener('keydown', onUserInteract);

    ensureRunning();
    openAudioWs();

    return () => {
      cancelled = true;
      if (reconnectTimer) clearTimeout(reconnectTimer);
      if (flushTimer) clearTimeout(flushTimer);
      stagedChunks = [];
      stagedSamplesTotal = 0;
      document.removeEventListener('visibilitychange', onVisibilityChange);
      window.removeEventListener('pointerdown', onUserInteract);
      window.removeEventListener('keydown', onUserInteract);
      try {
        if (ws) {
          ws.onopen = null;
          ws.onmessage = null;
          ws.onclose = null;
          ws.onerror = null;
          ws.close();
          ws = null;
        }
      } catch {
        // ignore
      }
      if (ctx.state !== 'closed') {
        ctx.close().catch(() => {});
      }
    };
  }, [
    camera.id,
    activeStream,
    muted,
    playerMode,
    metaInfo.audioMode,
    mseSessionSeq,
    tabSleeping,
  ]);

  // Snapshot polling fallback when MSE is unsupported by the client browser
  useEffect(() => {
    if (tabSleeping || playerMode !== 'snapshot' || snapshotUnavailable) return undefined;
    const timer = setInterval(() => {
      setSnapTick(Date.now());
    }, 1000);
    return () => clearInterval(timer);
  }, [tabSleeping, playerMode, snapshotUnavailable]);

  const videoMuted =
    muted || metaInfo.audioMode === 'separated_pcm' || metaInfo.audioMode === 'none';
  const displayVideoCodec = metaInfo.videoCodec || camera.runtime?.video_codec || null;
  const displayAudioCodec = metaInfo.audioCodec || camera.runtime?.audio_codec || null;
  const displayWidth = metaInfo.width || camera.runtime?.width || 0;
  const displayHeight = metaInfo.height || camera.runtime?.height || 0;
  const pcmKhzLabel = `${Math.round(pcmSampleRateLabel / 1000)}kHz PCM`;

  return (
    <div ref={rootRef} class="group relative bg-black rounded-xl overflow-hidden border border-slate-200 dark:border-emerald-950/60 shadow-sm flex flex-col">
      <div class="relative aspect-video w-full bg-slate-950 flex items-center justify-center overflow-hidden">
        {playerMode === 'snapshot' ? (
          snapshotUnavailable ? (
            <div class="px-4 text-center text-xs text-slate-400">
              {t('snapshotUnavailableHint')}
            </div>
          ) : (
            <img
              src={`/api/v1/streams/${camera.id}/snapshot.jpg?t=${snapTick}`}
              alt={camera.name}
              onError={() => setSnapshotUnavailable(true)}
              class="w-full h-full object-contain bg-black"
            />
          )
        ) : playerMode === 'hls' ? (
          <video
            ref={videoRef}
            src={`/api/v1/streams/${camera.id}/hls/index.m3u8?stream=${activeStream}`}
            autoPlay
            muted={videoMuted}
            playsInline
            class="w-full h-full object-contain bg-black"
          />
        ) : (
          <video
            ref={videoRef}
            autoPlay
            muted={videoMuted}
            playsInline
            class="w-full h-full object-contain bg-black"
          />
        )}

        {/* Top HUD */}
        <div class="absolute inset-x-0 top-0 p-2.5 bg-gradient-to-b from-black/75 via-black/35 to-transparent flex items-center justify-between gap-2 text-white">
          <div class="flex items-center gap-2 min-w-0">
            <span
              class={`w-2 h-2 rounded-full shrink-0 ${
                connected || (playerMode !== 'mse' && !snapshotUnavailable)
                  ? 'bg-emerald-400 animate-pulse'
                  : 'bg-amber-400'
              }`}
            />
            <span class="text-xs font-semibold truncate">{camera.name}</span>
            {!compact && displayVideoCodec && (
              <span class="hidden sm:inline-flex text-[10px] px-1.5 py-0.5 rounded bg-black/50 text-emerald-300 font-mono uppercase">
                {displayVideoCodec}
                {displayAudioCodec ? `+${displayAudioCodec}` : ''}
                {displayWidth > 0 ? ` • ${displayWidth}×${displayHeight}` : ''}
              </span>
            )}
          </div>
          <span class="text-[10px] px-1.5 py-0.5 rounded bg-emerald-600/85 font-semibold shrink-0">
            {playerMode === 'mse' ? (connected ? t('liveBadge') : '...') : playerMode.toUpperCase()}
          </span>
        </div>

        {/* Bottom HUD */}
        <div class="absolute inset-x-0 bottom-0 p-2 bg-gradient-to-t from-black/80 via-black/40 to-transparent flex flex-wrap items-center justify-between gap-1.5 text-white text-[11px]">
          <div class="flex items-center gap-1.5 min-w-0">
            {fallbackNotice && (
              <span class="px-1.5 py-0.5 rounded bg-amber-500/80 text-white text-[10px] truncate max-w-[200px]">
                {fallbackNotice}
              </span>
            )}
            {metaInfo.audioMode === 'separated_pcm' && !muted && (
              <span class="px-1.5 py-0.5 rounded bg-sky-500/80 text-white text-[10px] truncate">
                {t('audioSeparatedNoticeDynamic')} ({pcmKhzLabel})
              </span>
            )}
          </div>

          <div class="flex flex-wrap items-center gap-1 ml-auto min-w-0">
            {camera.sub_rtsp_url ? (
              <button
                type="button"
                onClick={handleToggleStream}
                title={activeStream === 'sub' ? t('streamSubSd') : t('streamMainHd')}
                class={`px-2 py-1 rounded font-semibold transition cursor-pointer ${
                  activeStream === 'main'
                    ? 'bg-emerald-600 hover:bg-emerald-500 text-white'
                    : 'bg-white/15 hover:bg-white/25 text-white'
                }`}
              >
                {activeStream === 'main' ? t('streamMainHd') : t('streamSubSd')}
              </button>
            ) : (
              <span class="px-2 py-1 rounded bg-white/10 text-slate-200 font-medium">
                {t('streamMainHd')}
              </span>
            )}
            <PushToTalkButton camera={camera} />
            {onToggleMute && (
              <button
                type="button"
                onClick={onToggleMute}
                title={muted ? t('unmuteAudio') : t('muteAudio')}
                aria-label={muted ? t('unmuteAudio') : t('muteAudio')}
                aria-pressed={!muted}
                class={`px-2 py-1 rounded font-medium transition cursor-pointer ${
                  muted ? 'bg-white/15 hover:bg-white/25' : 'bg-emerald-600 hover:bg-emerald-500'
                }`}
              >
                {muted ? '🔇' : '🔊'}
              </button>
            )}
            <button
              type="button"
              onClick={() =>
                downloadCameraSnapshot(camera.id, videoRef.current, t('snapshotUnavailableHint'))
              }
              title={t('snapshotBtn')}
              aria-label={t('snapshotBtn')}
              class="px-2 py-1 rounded bg-white/15 hover:bg-white/25 font-medium transition cursor-pointer"
            >
              📷
            </button>
            {onOpenPtz && camera.has_ptz && (
              <button
                type="button"
                onClick={() => onOpenPtz(camera)}
                title={t('ptzBtn')}
                aria-label={t('ptzBtn')}
                class="px-2 py-1 rounded bg-white/15 hover:bg-brand-500 font-semibold transition cursor-pointer"
              >
                PTZ
              </button>
            )}
            <button
              type="button"
              onClick={handleFullscreen}
              title={t('fullscreenBtn')}
              aria-label={`${t('fullscreenBtn')}: ${camera.name}`}
              class="min-w-9 h-8 px-2.5 rounded-lg bg-emerald-600/90 hover:bg-emerald-500 text-white text-sm font-bold transition cursor-pointer shadow"
            >
              ⛶
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
