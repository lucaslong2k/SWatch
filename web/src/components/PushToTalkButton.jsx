import { useEffect, useRef, useState } from 'preact/hooks';
import { locale, pushToast } from '../state/appStore.js';
import { translate } from '../utils/i18n.js';
import { buildWsUrl } from '../utils/wsClient.js';

export function PushToTalkButton({ camera }) {
  const t = (k) => translate(locale.value, k);
  const [talking, setTalking] = useState(false);
  const cleanupRef = useRef(null);

  const stopTalk = () => {
    if (cleanupRef.current) {
      cleanupRef.current();
      cleanupRef.current = null;
    }
    setTalking(false);
  };

  useEffect(() => () => stopTalk(), [camera?.id]);

  if (!camera?.has_two_way_audio && camera?.ingest_engine !== 'go2rtc') {
    return null;
  }

  const startTalk = async (e) => {
    e?.preventDefault?.();
    if (talking) return;
    setTalking(true);

    let stopped = false;
    let stream = null;
    let ctx = null;
    let proc = null;
    let srcNode = null;
    let ws = null;

    const cleanup = () => {
      stopped = true;
      try {
        proc?.disconnect();
      } catch {}
      try {
        srcNode?.disconnect();
      } catch {}
      try {
        stream?.getTracks().forEach((tr) => tr.stop());
      } catch {}
      try {
        ctx?.close?.().catch(() => {});
      } catch {}
      try {
        ws?.close();
      } catch {}
    };
    cleanupRef.current = cleanup;

    try {
      const AudioCtx = window.AudioContext || window.webkitAudioContext;
      if (!navigator.mediaDevices?.getUserMedia || !AudioCtx) {
        pushToast(t('pttMicDenied'), 'error');
        stopTalk();
        return;
      }

      ws = new WebSocket(buildWsUrl(`/api/v1/streams/${camera.id}/backchannel`));
      ws.binaryType = 'arraybuffer';
      ws.onclose = (ev) => {
        if (!stopped && ev.code && ev.code !== 1000) {
          pushToast(t('pttBusy'), 'error');
          stopTalk();
        }
      };

      stream = await navigator.mediaDevices.getUserMedia({ audio: true, video: false });
      if (stopped) {
        cleanup();
        return;
      }
      ctx = new AudioCtx({ sampleRate: 8000 });
      srcNode = ctx.createMediaStreamSource(stream);
      proc = ctx.createScriptProcessor(1024, 1, 1);
      proc.onaudioprocess = (audioEv) => {
        if (stopped || !ws || ws.readyState !== WebSocket.OPEN) return;
        const f32 = audioEv.inputBuffer.getChannelData(0);
        const pcm16 = new Int16Array(f32.length);
        for (let i = 0; i < f32.length; i += 1) {
          const s = Math.max(-1, Math.min(1, f32[i]));
          pcm16[i] = s < 0 ? s * 0x8000 : s * 0x7fff;
        }
        ws.send(pcm16.buffer);
      };
      srcNode.connect(proc);
      proc.connect(ctx.destination);
    } catch {
      pushToast(t('pttMicDenied'), 'error');
      stopTalk();
    }
  };

  return (
    <button
      type="button"
      onPointerDown={startTalk}
      onPointerUp={stopTalk}
      onPointerLeave={stopTalk}
      onPointerCancel={stopTalk}
      title={talking ? t('pttTalking') : t('pttHoldToTalk')}
      aria-label={talking ? t('pttTalking') : t('pttHoldToTalk')}
      aria-pressed={talking}
      class={`px-2 py-1 rounded font-semibold transition cursor-pointer select-none ${
        talking
          ? 'bg-rose-600 text-white animate-pulse'
          : 'bg-white/15 hover:bg-white/25 text-white'
      }`}
    >
      {talking ? `🎙️ ${t('liveBadge')}` : '🎤'}
    </button>
  );
}
