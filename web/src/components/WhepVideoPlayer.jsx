import { useEffect, useRef, useState } from 'preact/hooks';
import { locale } from '../state/appStore.js';
import { translate } from '../utils/i18n.js';
import { downloadCameraSnapshot } from '../utils/snapshotHelper.js';
import { enterFullscreen, watchFullscreenExit } from '../utils/fullscreen.js';
import { PushToTalkButton } from './PushToTalkButton.jsx';

export function WhepVideoPlayer({
  camera,
  stream = 'sub',
  streamSeq = 0,
  muted = true,
  onToggleMute,
  onExpand,
  onOpenPtz,
  onFallbackMse,
  onModeDetected,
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
  const [activeStream, setActiveStream] = useState(
    stream === 'main' || !camera.sub_rtsp_url ? 'main' : 'sub',
  );
  const [connected, setConnected] = useState(false);
  const [whepMode, setWhepMode] = useState('go2rtc');

  useEffect(() => {
    setActiveStream(stream === 'main' || !camera.sub_rtsp_url ? 'main' : 'sub');
  }, [camera.id, stream, streamSeq, camera.sub_rtsp_url]);

  useEffect(() => {
    const videoEl = videoRef.current;
    if (!videoEl || typeof window.RTCPeerConnection === 'undefined') {
      onFallbackMse?.(camera.id, t('whepFallbackNotice'));
      return undefined;
    }

    let cancelled = false;
    let sessionLocation = null;
    const abortCtrl = typeof AbortController !== 'undefined' ? new AbortController() : null;
    const pc = new window.RTCPeerConnection({ iceServers: [] });
    setConnected(false);

    pc.addTransceiver('video', { direction: 'recvonly' });
    pc.addTransceiver('audio', { direction: 'recvonly' });

    pc.ontrack = (ev) => {
      if (cancelled || !videoEl) return;
      if (ev.streams && ev.streams[0]) {
        videoEl.srcObject = ev.streams[0];
      } else {
        const ms = videoEl.srcObject || new MediaStream();
        ms.addTrack(ev.track);
        videoEl.srcObject = ms;
      }
      videoEl.play?.().catch(() => {});
    };

    const fallbackTimer = setTimeout(() => {
      if (!cancelled && pc.connectionState !== 'connected') {
        onFallbackMse?.(camera.id, t('whepFallbackNotice'));
      }
    }, 5000);

    pc.onconnectionstatechange = () => {
      if (cancelled) return;
      if (pc.connectionState === 'connected') {
        clearTimeout(fallbackTimer);
        setConnected(true);
      } else if (pc.connectionState === 'failed' || pc.connectionState === 'disconnected') {
        onFallbackMse?.(camera.id, t('whepFallbackNotice'));
      }
    };

    (async () => {
      try {
        const offer = await pc.createOffer();
        await pc.setLocalDescription(offer);
        const resp = await fetch(
          `/api/v1/streams/${camera.id}/whep?stream=${activeStream}`,
          {
            method: 'POST',
            headers: { 'Content-Type': 'application/sdp' },
            credentials: 'include',
            body: offer.sdp || '',
            signal: abortCtrl?.signal,
          },
        );
        if (!resp.ok) {
          throw new Error(`WHEP HTTP ${resp.status}`);
        }
        const loc = resp.headers.get('location');
        if (cancelled) {
          if (loc) {
            fetch(loc, { method: 'DELETE', credentials: 'include' }).catch(() => {});
          }
          return;
        }
        sessionLocation = loc;
        const detectedMode = resp.headers.get('X-SWatch-WHEP-Mode') || 'go2rtc';
        setWhepMode(detectedMode);
        onModeDetected?.(camera.id, detectedMode);
        const answerSdp = await resp.text();
        if (!cancelled) {
          await pc.setRemoteDescription({ type: 'answer', sdp: answerSdp });
        }
      } catch {
        if (!cancelled) {
          onFallbackMse?.(camera.id, t('whepFallbackNotice'));
        }
      }
    })();

    return () => {
      cancelled = true;
      clearTimeout(fallbackTimer);
      try {
        abortCtrl?.abort();
      } catch {}
      pc.ontrack = null;
      pc.onconnectionstatechange = null;
      try {
        pc.close();
      } catch {}
      if (sessionLocation) {
        fetch(sessionLocation, { method: 'DELETE', credentials: 'include' }).catch(() => {});
      }
      if (videoEl) {
        videoEl.srcObject = null;
      }
    };
  }, [camera.id, activeStream]);

  return (
    <div ref={rootRef} class="group relative bg-black rounded-xl overflow-hidden border border-slate-200 dark:border-emerald-950/60 shadow-sm flex flex-col">
      <div class="relative aspect-video w-full bg-slate-950 flex items-center justify-center overflow-hidden">
        <video
          ref={videoRef}
          autoPlay
          muted={muted}
          playsInline
          class="w-full h-full object-contain bg-black"
        />

        <div class="absolute inset-x-0 top-0 p-2.5 bg-gradient-to-b from-black/75 via-black/35 to-transparent flex items-center justify-between gap-2 text-white">
          <div class="flex items-center gap-2 min-w-0">
            <span
              class={`w-2 h-2 rounded-full shrink-0 ${
                connected ? 'bg-emerald-400 animate-pulse' : 'bg-sky-400 animate-pulse'
              }`}
            />
            <span class="text-xs font-semibold truncate">{camera.name}</span>
            {!compact && (
              <span
                title={t('whepGo2rtcNotice')}
                class="hidden sm:inline-flex text-[10px] px-1.5 py-0.5 rounded bg-black/50 font-mono uppercase text-emerald-300"
              >
                {whepMode === 'go2rtc' ? 'WHEP • GO2RTC' : 'WHEP'}
                {camera.runtime?.video_codec ? ` • ${camera.runtime.video_codec}` : ''}
              </span>
            )}
          </div>
          <span class="text-[10px] px-1.5 py-0.5 rounded bg-sky-600/85 font-semibold shrink-0">
            {connected ? 'WEBRTC' : t('whepConnecting')}
          </span>
        </div>

        <div class="absolute inset-x-0 bottom-0 p-2 bg-gradient-to-t from-black/80 via-black/40 to-transparent flex flex-wrap items-center justify-end gap-1 text-white text-[11px] min-w-0">
          {camera.sub_rtsp_url ? (
            <button
              type="button"
              onClick={() => setActiveStream((s) => (s === 'sub' ? 'main' : 'sub'))}
              class="px-2 py-1 rounded bg-white/15 hover:bg-white/25 font-semibold cursor-pointer"
            >
              {activeStream === 'main' ? t('streamMainHd') : t('streamSubSd')}
            </button>
          ) : null}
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
  );
}
