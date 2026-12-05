import { useEffect, useRef, useState } from 'preact/hooks';
import { theme } from '../state/appStore.js';
import { msToTimeInput as formatClock } from '../utils/playbackHelpers.js';

const BAND_COLORS = {
  continuous: '#10b981',
  event: '#f59e0b',
  pinned: '#8b5cf6',
  recovered: '#f97316',
};

export function TimelineScrubber({
  fromMs,
  toMs,
  bands = [],
  events = [],
  playheadMs,
  onSeek,
}) {
  const canvasRef = useRef(null);
  const [dragging, setDragging] = useState(false);
  const [dragMs, setDragMs] = useState(null);
  const [hoverMs, setHoverMs] = useState(null);
  const [hoverX, setHoverX] = useState(0);
  const activePlayheadMs = dragMs ?? playheadMs;

  const clientXToMs = (clientX) => {
    const canvas = canvasRef.current;
    if (!canvas || toMs <= fromMs) return fromMs;
    const rect = canvas.getBoundingClientRect();
    const ratio = Math.min(1, Math.max(0, (clientX - rect.left) / Math.max(1, rect.width)));
    return Math.round(fromMs + ratio * (toMs - fromMs));
  };

  useEffect(() => {
    let rafId = 0;
    const draw = () => {
      const canvas = canvasRef.current;
      if (!canvas) return;
      const dpr = window.devicePixelRatio || 1;
      const cssW = canvas.clientWidth || 800;
      const cssH = canvas.clientHeight || 88;
      if (canvas.width !== Math.floor(cssW * dpr) || canvas.height !== Math.floor(cssH * dpr)) {
        canvas.width = Math.floor(cssW * dpr);
        canvas.height = Math.floor(cssH * dpr);
      }

      const ctx = canvas.getContext('2d');
      ctx.save();
      ctx.scale(dpr, dpr);

      const isDark = theme.value === 'dark';
      ctx.fillStyle = isDark ? '#0c1510' : '#f8fafc';
      ctx.fillRect(0, 0, cssW, cssH);

      const span = Math.max(1, toMs - fromMs);
      const trackY = 26;
      const trackH = 30;

      // Empty base track
      ctx.fillStyle = isDark ? '#1e293b' : '#e2e8f0';
      ctx.fillRect(0, trackY, cssW, trackH);

      // Recorded bands
      for (const band of bands) {
        const x1 = Math.max(0, ((band.start_ms - fromMs) / span) * cssW);
        const x2 = Math.min(cssW, ((band.end_ms - fromMs) / span) * cssW);
        const w = Math.max(2, x2 - x1);
        ctx.fillStyle = BAND_COLORS[band.kind] || BAND_COLORS.continuous;
        ctx.fillRect(x1, trackY, w, trackH);
      }

      // Event ticks
      for (const ev of events) {
        const ex = ((ev.start_time_ms - fromMs) / span) * cssW;
        if (ex < 0 || ex > cssW) continue;
        ctx.fillStyle = ev.severity === 'crit' ? '#f43f5e' : '#fbbf24';
        ctx.beginPath();
        ctx.arc(ex, trackY - 7, 4, 0, Math.PI * 2);
        ctx.fill();
      }

      // Time ruler ticks
      const tickCount = cssW < 520 ? 4 : 8;
      ctx.fillStyle = isDark ? '#94a3b8' : '#475569';
      ctx.strokeStyle = isDark ? '#334155' : '#cbd5e1';
      ctx.font = '11px ui-monospace, SFMono-Regular, monospace';
      for (let i = 0; i <= tickCount; i += 1) {
        const ratio = i / tickCount;
        const tx = ratio * cssW;
        const tMs = Math.round(fromMs + ratio * span);
        ctx.beginPath();
        ctx.moveTo(tx, trackY + trackH);
        ctx.lineTo(tx, trackY + trackH + 6);
        ctx.stroke();

        const label = formatClock(tMs).slice(0, 5);
        const alignedX = i === 0 ? 4 : i === tickCount ? tx - 38 : tx - 16;
        ctx.fillText(label, alignedX, cssH - 8);
      }

      // Playhead line
      if (activePlayheadMs >= fromMs && activePlayheadMs <= toMs) {
        const px = ((activePlayheadMs - fromMs) / span) * cssW;
        ctx.strokeStyle = '#ef4444';
        ctx.lineWidth = 2;
        ctx.beginPath();
        ctx.moveTo(px, 4);
        ctx.lineTo(px, trackY + trackH + 6);
        ctx.stroke();

        ctx.fillStyle = '#ef4444';
        ctx.beginPath();
        ctx.moveTo(px - 5, 4);
        ctx.lineTo(px + 5, 4);
        ctx.lineTo(px, 12);
        ctx.closePath();
        ctx.fill();
      }

      ctx.restore();
    };

    rafId = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(rafId);
  }, [fromMs, toMs, bands, events, activePlayheadMs, theme.value]);

  const handlePointerDown = (e) => {
    setDragging(true);
    e.currentTarget.setPointerCapture?.(e.pointerId);
    const ts = clientXToMs(e.clientX);
    setDragMs(ts);
    setHoverMs(ts);
  };

  const handlePointerMove = (e) => {
    const rect = canvasRef.current?.getBoundingClientRect();
    if (rect) {
      setHoverX(Math.min(rect.width - 60, Math.max(0, e.clientX - rect.left - 24)));
    }
    const ts = clientXToMs(e.clientX);
    setHoverMs(ts);
    if (dragging) {
      setDragMs(ts);
    }
  };

  const commitDrag = (e) => {
    if (!dragging) return;
    const finalTs = e ? clientXToMs(e.clientX) : dragMs;
    setDragging(false);
    setDragMs(null);
    if (finalTs != null && onSeek) {
      onSeek(finalTs);
    }
  };

  return (
    <div class="relative select-none rounded-xl overflow-hidden border border-slate-200 dark:border-emerald-950/60">
      <canvas
        ref={canvasRef}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={commitDrag}
        onPointerCancel={commitDrag}
        onPointerLeave={() => {
          if (!dragging) {
            setHoverMs(null);
          }
        }}
        class="w-full h-[88px] block cursor-crosshair touch-none"
      />
      {hoverMs && (
        <div
          style={{ left: `${hoverX}px` }}
          class="pointer-events-none absolute top-1 px-1.5 py-0.5 rounded bg-slate-900/90 text-white text-[10px] font-mono"
        >
          {formatClock(hoverMs)}
        </div>
      )}
    </div>
  );
}
