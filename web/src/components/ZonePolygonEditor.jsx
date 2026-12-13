import { useEffect, useRef, useState } from 'preact/hooks';
import { Check, Eye, EyeOff, Plus, Trash2, X } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { pushToast, t } from '../state/appStore.js';

const ZONE_META = {
  detection: { color: '#10B981', labelKey: 'zoneTypeDetection' },
  motion_mask: { color: '#F59E0B', labelKey: 'zoneTypeMotionMask' },
  privacy_mask: { color: '#1E293B', labelKey: 'zoneTypePrivacyMask' },
};

export function ZonePolygonEditor({ camera, onClose }) {
  const svgRef = useRef(null);
  const [zones, setZones] = useState([]);
  const [zoneType, setZoneType] = useState('detection');
  const [name, setName] = useState('');
  const [draftPoints, setDraftPoints] = useState([]);
  const [dragIdx, setDragIdx] = useState(null);
  const [saving, setSaving] = useState(false);
  const [snapFailed, setSnapFailed] = useState(false);
  const [snapTick] = useState(() => Date.now());

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === 'Escape' && !saving) onClose?.();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [saving, onClose]);

  const loadZones = async () => {
    try {
      const list = await apiRequest(`/api/v1/cameras/${camera.id}/zones`);
      setZones(list || []);
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  useEffect(() => {
    loadZones();
  }, [camera.id]);

  const toNorm = (evt) => {
    const svg = svgRef.current;
    if (!svg) return null;
    const rect = svg.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const clientX = evt.touches ? evt.touches[0].clientX : evt.clientX;
    const clientY = evt.touches ? evt.touches[0].clientY : evt.clientY;
    const nx = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
    const ny = Math.min(1, Math.max(0, (clientY - rect.top) / rect.height));
    return [Number(nx.toFixed(4)), Number(ny.toFixed(4))];
  };

  const handleSvgClick = (evt) => {
    if (dragIdx !== null) return;
    const pt = toNorm(evt);
    if (!pt) return;
    setDraftPoints((prev) => [...prev, pt]);
  };

  const handlePointerMove = (evt) => {
    if (dragIdx === null) return;
    const pt = toNorm(evt);
    if (!pt) return;
    setDraftPoints((prev) => prev.map((p, idx) => (idx === dragIdx ? pt : p)));
  };

  const handleCreate = async () => {
    if (draftPoints.length < 3) {
      pushToast(t.value('zoneDrawHint'), 'error');
      return;
    }
    setSaving(true);
    try {
      await apiRequest(`/api/v1/cameras/${camera.id}/zones`, {
        method: 'POST',
        body: {
          name: name.trim() || `${zoneType} ${zones.length + 1}`,
          zone_type: zoneType,
          polygon_norm: draftPoints,
          color_hex: ZONE_META[zoneType]?.color || '#10B981',
          enabled: true,
        },
      });
      setName('');
      setDraftPoints([]);
      pushToast(t.value('savedSuccessToast'), 'info');
      await loadZones();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setSaving(false);
    }
  };

  const handleToggleZone = async (z) => {
    try {
      await apiRequest(`/api/v1/zones/${z.id}`, {
        method: 'PUT',
        body: { enabled: !z.enabled },
      });
      await loadZones();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleDeleteZone = async (id) => {
    try {
      await apiRequest(`/api/v1/zones/${id}`, { method: 'DELETE' });
      await loadZones();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const activeColor = ZONE_META[zoneType]?.color || '#10B981';

  return (
    <div
      class="fixed inset-0 z-50 flex items-center justify-center p-3 sm:p-5 bg-black/70 backdrop-blur-sm"
      onClick={() => {
        if (!saving && dragIdx === null) onClose?.();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="zone-editor-modal-title"
        onClick={(e) => e.stopPropagation()}
        class="w-full max-w-4xl max-h-[90dvh] flex flex-col rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden"
      >
        <div class="flex items-center justify-between px-5 py-3.5 border-b border-slate-200 dark:border-slate-800 shrink-0">
          <h3 id="zone-editor-modal-title" class="font-bold text-sm sm:text-base text-slate-900 dark:text-white truncate">
            {t.value('zonesModalTitle')} — {camera.name}
          </h3>
          <button
            type="button"
            onClick={onClose}
            aria-label={t.value('close')}
            class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
          >
            <X class="w-4 h-4" />
          </button>
        </div>

        <div class="p-4 sm:p-5 overflow-y-auto grid grid-cols-1 lg:grid-cols-3 gap-4">
          <div class="lg:col-span-2 space-y-2">
            <div class="relative aspect-video w-full rounded-xl overflow-hidden bg-slate-950 border border-slate-700 select-none touch-none">
              {snapFailed ? (
                <div class="w-full h-full flex items-center justify-center px-4 text-center text-xs text-slate-400">
                  {t.value('snapshotUnavailableHint')}
                </div>
              ) : (
                <img
                  src={`/api/v1/streams/${camera.id}/snapshot.jpg?t=${snapTick}`}
                  alt={camera.name}
                  onError={() => setSnapFailed(true)}
                  class="w-full h-full object-contain pointer-events-none"
                />
              )}
              <svg
                ref={svgRef}
                viewBox="0 0 1000 1000"
                preserveAspectRatio="none"
                onClick={handleSvgClick}
                onPointerMove={handlePointerMove}
                onPointerUp={() => setDragIdx(null)}
                onPointerLeave={() => setDragIdx(null)}
                class="absolute inset-0 w-full h-full cursor-crosshair"
              >
                {zones
                  .filter((z) => z.enabled)
                  .map((z) => {
                    const pts = (z.polygon_norm || [])
                      .map(([x, y]) => `${x * 1000},${y * 1000}`)
                      .join(' ');
                    const color = z.color_hex || ZONE_META[z.zone_type]?.color || '#10B981';
                    return (
                      <polygon
                        key={z.id}
                        points={pts}
                        fill={z.zone_type === 'privacy_mask' ? 'rgba(15,23,42,0.75)' : `${color}33`}
                        stroke={color}
                        strokeWidth="4"
                      />
                    );
                  })}

                {draftPoints.length > 0 && (
                  <>
                    <polygon
                      points={draftPoints.map(([x, y]) => `${x * 1000},${y * 1000}`).join(' ')}
                      fill={`${activeColor}33`}
                      stroke={activeColor}
                      strokeWidth="4"
                      strokeDasharray="10 6"
                    />
                    {draftPoints.map(([x, y], idx) => (
                      <circle
                        key={idx}
                        cx={x * 1000}
                        cy={y * 1000}
                        r="14"
                        fill={activeColor}
                        stroke="#fff"
                        strokeWidth="3"
                        class="cursor-grab"
                        onPointerDown={(e) => {
                          e.stopPropagation();
                          setDragIdx(idx);
                        }}
                      />
                    ))}
                  </>
                )}
              </svg>
            </div>
            <p class="text-[11px] text-slate-500 dark:text-slate-400">{t.value('zoneDrawHint')}</p>
          </div>

          <div class="space-y-3 text-xs">
            <div class="p-3 rounded-xl border border-slate-200 dark:border-slate-800 space-y-2.5 bg-slate-50/70 dark:bg-white/[0.02]">
              <select
                id="zone-type-select"
                name="zone_type"
                aria-label={t.value('zonesModalTitle')}
                value={zoneType}
                onChange={(e) => setZoneType(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-xs font-semibold"
              >
                <option value="detection">{t.value('zoneTypeDetection')}</option>
                <option value="motion_mask">{t.value('zoneTypeMotionMask')}</option>
                <option value="privacy_mask">{t.value('zoneTypePrivacyMask')}</option>
              </select>
              <input
                id="zone-name-input"
                name="zone_name"
                aria-label={t.value('zoneNamePlaceholder')}
                type="text"
                value={name}
                onInput={(e) => setName(e.target.value)}
                placeholder={t.value('zoneNamePlaceholder')}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-xs"
              />
              <div class="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  onClick={() => setDraftPoints([])}
                  class="h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 text-xs font-medium cursor-pointer"
                >
                  {t.value('zoneClearDraft')} ({draftPoints.length})
                </button>
                <button
                  type="button"
                  disabled={saving || draftPoints.length < 3}
                  onClick={handleCreate}
                  class="h-9 flex-1 inline-flex items-center justify-center gap-1 px-3 rounded-xl bg-brand-500 text-white font-semibold hover:bg-brand-600 disabled:opacity-50 cursor-pointer"
                >
                  <Plus class="w-3.5 h-3.5" />
                  <span>{t.value('zoneSaveBtn')}</span>
                </button>
              </div>
            </div>

            <div class="space-y-1.5">
              <div class="font-bold text-slate-700 dark:text-slate-300">{t.value('zoneListTitle')}</div>
              {zones.length === 0 ? (
                <div class="p-3 rounded-xl border border-dashed border-slate-300 dark:border-slate-700 text-slate-500">
                  {t.value('zoneNoZones')}
                </div>
              ) : (
                zones.map((z) => (
                  <div
                    key={z.id}
                    class="flex items-center justify-between gap-2 p-2.5 rounded-xl border border-slate-200 dark:border-slate-800"
                  >
                    <div class="flex items-center gap-2 min-w-0">
                      <span
                        class="w-3 h-3 rounded-full shrink-0"
                        style={{ backgroundColor: z.color_hex || '#10B981' }}
                      />
                      <div class="min-w-0">
                        <div class="font-semibold truncate">{z.name}</div>
                        <div class="text-[10px] text-slate-500">
                          {t.value(ZONE_META[z.zone_type]?.labelKey || 'zoneTypeDetection')}
                        </div>
                      </div>
                    </div>
                    <div class="flex items-center gap-1 shrink-0">
                      <button
                        type="button"
                        onClick={() => handleToggleZone(z)}
                        aria-label={`${t.value('ariaToggleVisibility')} ${z.name}`}
                        class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                      >
                        {z.enabled ? <Eye class="w-3.5 h-3.5 text-emerald-500" /> : <EyeOff class="w-3.5 h-3.5 text-slate-400" />}
                      </button>
                      <button
                        type="button"
                        onClick={() => handleDeleteZone(z.id)}
                        aria-label={`${t.value('deleteBtn')} ${z.name}`}
                        class="p-1.5 rounded-lg text-rose-500 hover:bg-rose-500/10 cursor-pointer"
                      >
                        <Trash2 class="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>
                ))
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
