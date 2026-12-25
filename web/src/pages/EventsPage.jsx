import { useEffect, useState } from 'preact/hooks';
import { Cloud, Eye, RefreshCw, X } from 'lucide-preact';
import {
  lastOffsiteSync,
  liveEvents,
  locale,
  playbackJumpTarget,
  pushToast,
  unreadEventsCount,
} from '../state/appStore.js';
import { apiRequest } from '../utils/apiClient.js';
import { formatDateTimeMs } from '../utils/formatters.js';
import { translate } from '../utils/i18n.js';
import { navigate } from '../utils/router.js';
import { localizeEventType } from '../utils/statusLocalizer.js';

const SEVERITY_BADGE = {
  crit: 'bg-rose-500/15 text-rose-700 dark:text-rose-300 border-rose-500/30',
  warn: 'bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30',
  info: 'bg-sky-500/15 text-sky-700 dark:text-sky-300 border-sky-500/30',
};

const OFFSITE_BADGE = {
  synced: 'bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30',
  pending: 'bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30',
  failed: 'bg-rose-500/15 text-rose-700 dark:text-rose-300 border-rose-500/30',
};

function parseBboxes(bboxJson) {
  if (!bboxJson) return [];
  try {
    const parsed = JSON.parse(bboxJson);
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
}

export function EventsPage() {
  const t = (k, params = null) => translate(locale.value, k, params);
  const [events, setEvents] = useState([]);
  const [cameras, setCameras] = useState([]);
  const [cameraFilter, setCameraFilter] = useState('');
  const [typeFilter, setTypeFilter] = useState('');
  const [labelFilter, setLabelFilter] = useState('');
  const [sevFilter, setSevFilter] = useState('');
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [retryingId, setRetryingId] = useState(null);
  const [inspectEvent, setInspectEvent] = useState(null);
  const [inspectImgFailed, setInspectImgFailed] = useState(false);

  useEffect(() => {
    if (!inspectEvent) return undefined;
    setInspectImgFailed(false);
    const onKeyDown = (e) => {
      if (e.key === 'Escape') setInspectEvent(null);
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [inspectEvent]);

  const loadData = async () => {
    setLoading(true);
    setLoadError('');
    try {
      const qs = new URLSearchParams();
      if (cameraFilter) qs.set('camera_id', cameraFilter);
      if (typeFilter) qs.set('event_type', typeFilter);
      if (labelFilter.trim()) qs.set('label', labelFilter.trim());
      if (sevFilter) qs.set('severity', sevFilter);
      qs.set('limit', '150');

      const [evRes, camRes] = await Promise.all([
        apiRequest(`/api/v1/events?${qs.toString()}`),
        apiRequest('/api/v1/cameras'),
      ]);
      setEvents(evRes?.items || []);
      setCameras(camRes?.items || camRes || []);
    } catch (err) {
      setLoadError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    unreadEventsCount.value = 0;
    loadData();
  }, [cameraFilter, typeFilter, labelFilter, sevFilter]);

  useEffect(() => {
    if (liveEvents.value.length > 0) {
      loadData();
    }
  }, [liveEvents.value.length]);

  useEffect(() => {
    const upd = lastOffsiteSync.value;
    if (!upd?.event_id) return;
    setEvents((prev) =>
      prev.map((ev) =>
        ev.id === upd.event_id
          ? {
              ...ev,
              offsite_sync_status: upd.status,
              offsite_object_key: upd.object_key || ev.offsite_object_key,
            }
          : ev,
      ),
    );
  }, [lastOffsiteSync.value]);

  const handlePin = async (evObj) => {
    const nextPinned = !evObj.is_pinned;
    try {
      await apiRequest(`/api/v1/events/${evObj.id}/pin`, {
        method: 'POST',
        body: { is_pinned: nextPinned },
      });
      pushToast(nextPinned ? t('pinnedSuccess') : t('unpinnedSuccessToast'), 'success');
      setEvents((prev) =>
        prev.map((ev) => (ev.id === evObj.id ? { ...ev, is_pinned: nextPinned } : ev)),
      );
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleRetryOffsite = async (evObj) => {
    setRetryingId(evObj.id);
    try {
      const res = await apiRequest(`/api/v1/events/${evObj.id}/retry-offsite`, {
        method: 'POST',
        timeoutMs: 30_000,
      });
      setEvents((prev) =>
        prev.map((ev) =>
          ev.id === evObj.id
            ? {
                ...ev,
                offsite_sync_status: res?.offsite_sync_status || 'synced',
                offsite_object_key: res?.offsite_object_key || ev.offsite_object_key,
              }
            : ev,
        ),
      );
      pushToast(res?.offsite_object_key || t('offsiteSynced'), 'info');
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setRetryingId(null);
    }
  };

  const handleJumpTimeline = (ev) => {
    playbackJumpTarget.value = {
      cameraId: ev.camera_id,
      tsMs: ev.start_time_ms,
    };
    navigate(`/timeline?cam=${ev.camera_id}&ts=${ev.start_time_ms}`);
  };

  const offsiteLabel = (st) => {
    if (st === 'synced') return t('offsiteSynced');
    if (st === 'pending') return t('offsitePending');
    if (st === 'failed') return t('offsiteFailed');
    return '';
  };

  const inspectBoxes = inspectEvent ? parseBboxes(inspectEvent.bbox_json) : [];

  return (
    <div class="space-y-4">
      <div class="flex flex-col lg:flex-row lg:items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white">
            {t('eventsTitle')}
          </h1>
          <p class="text-xs text-slate-500 dark:text-slate-400">
            {t('eventsSubtitle')}
          </p>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 lg:flex lg:flex-wrap items-center gap-2 w-full lg:w-auto">
          <select
            id="events-filter-camera"
            name="camera_id"
            aria-label={t('allCameras')}
            value={cameraFilter}
            onChange={(e) => setCameraFilter(e.target.value)}
            class="h-9 w-full lg:w-auto px-3 rounded-xl text-xs border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] text-slate-800 dark:text-slate-100"
          >
            <option value="">{t('allCameras')}</option>
            {cameras.map((c) => (
              <option key={c.id} value={String(c.id)}>
                {c.name}
              </option>
            ))}
          </select>

          <select
            id="events-filter-type"
            name="event_type"
            aria-label={t('allEventTypes')}
            value={typeFilter}
            onChange={(e) => setTypeFilter(e.target.value)}
            class="h-9 w-full lg:w-auto px-3 rounded-xl text-xs border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] text-slate-800 dark:text-slate-100"
          >
            <option value="">{t('allEventTypes')}</option>
            <option value="ai_object">{t('eventAiObject')}</option>
            <option value="motion">{t('eventMotion')}</option>
            <option value="tamper">{t('eventTamper')}</option>
            <option value="line_crossing">{t('eventLineCrossing')}</option>
            <option value="onvif">{t('eventGeneric')}</option>
          </select>

          <input
            id="events-filter-label"
            name="label"
            aria-label={t('filterAiLabelPlaceholder')}
            type="text"
            value={labelFilter}
            onInput={(e) => setLabelFilter(e.target.value)}
            placeholder={t('filterAiLabelPlaceholder')}
            class="h-9 w-full lg:w-44 min-w-0 px-3 rounded-xl text-xs border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] text-slate-800 dark:text-slate-100"
          />

          <select
            id="events-filter-severity"
            name="severity"
            aria-label={t('severityAll')}
            value={sevFilter}
            onChange={(e) => setSevFilter(e.target.value)}
            class="h-9 w-full lg:w-auto px-3 rounded-xl text-xs border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] text-slate-800 dark:text-slate-100"
          >
            <option value="">{t('severityAll')}</option>
            <option value="crit">{t('severityCrit')}</option>
            <option value="warn">{t('severityWarn')}</option>
            <option value="info">{t('severityInfo')}</option>
          </select>
        </div>
      </div>

      {loadError && (
        <div
          role="alert"
          class="p-4 rounded-2xl border border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-200 flex flex-wrap items-center justify-between gap-2 text-xs font-medium"
        >
          <span>{loadError}</span>
          <button
            type="button"
            onClick={loadData}
            class="h-8 px-3 rounded-lg bg-rose-600 text-white font-semibold hover:bg-rose-700 cursor-pointer"
          >
            {t('retryBtn')}
          </button>
        </div>
      )}

      {loading ? (
        <div class="p-8 text-center text-sm text-slate-500">{t('loadingLabel')}</div>
      ) : events.length === 0 ? (
        <div class="p-8 rounded-2xl border border-dashed border-slate-300 dark:border-emerald-950/60 text-center text-sm text-slate-500 dark:text-slate-400">
          {t('noEventsYet')}
        </div>
      ) : (
        <div class="space-y-2">
          {events.map((ev) => {
            const hasAi = ev.event_type === 'ai_object' || Boolean(ev.bbox_json);
            const showCloudBadge = ev.offsite_sync_status && ev.offsite_sync_status !== 'none';
            return (
              <div
                key={ev.id}
                class="p-4 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] flex flex-col lg:flex-row lg:items-center justify-between gap-3 min-w-0"
              >
                <div class="flex items-start gap-3 min-w-0 flex-1">
                  <span
                    class={`px-2 py-0.5 rounded-full text-[11px] font-semibold uppercase border shrink-0 ${
                      SEVERITY_BADGE[ev.severity] || SEVERITY_BADGE.info
                    }`}
                  >
                    {ev.severity === 'crit'
                      ? t('severityCrit')
                      : ev.severity === 'warn'
                        ? t('severityWarn')
                        : t('severityInfo')}
                  </span>
                  <div class="min-w-0 flex-1 space-y-1">
                    <div class="text-sm font-semibold text-slate-900 dark:text-white flex flex-wrap items-center gap-2">
                      <span class="break-words">
                        {ev.camera_name || t('cameraNumberLabel', { id: ev.camera_id })} •{' '}
                        {localizeEventType(ev.label || ev.event_type, locale.value)}
                      </span>
                      {hasAi && (
                        <span class="px-2 py-0.5 rounded-md text-[10px] font-bold bg-violet-500/15 text-violet-700 dark:text-violet-300 border border-violet-500/30">
                          AI {ev.label} {Math.round((ev.confidence || 0) * 100)}%
                        </span>
                      )}
                      {showCloudBadge && (
                        <span
                          class={`inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold border ${
                            OFFSITE_BADGE[ev.offsite_sync_status] || OFFSITE_BADGE.pending
                          }`}
                        >
                          <Cloud class="w-3 h-3" />
                          <span>{offsiteLabel(ev.offsite_sync_status)}</span>
                        </span>
                      )}
                    </div>
                    <div class="text-xs text-slate-500 dark:text-slate-400 break-all">
                      {formatDateTimeMs(ev.start_time_ms, locale.value)}
                      {ev.topic ? ` • ${ev.topic}` : ''}
                      {ev.offsite_object_key ? ` • ${ev.offsite_object_key}` : ''}
                    </div>
                  </div>
                </div>

                <div class="flex flex-wrap items-center gap-2 pt-2.5 lg:pt-0 border-t lg:border-t-0 border-slate-100 dark:border-emerald-950/50 w-full lg:w-auto justify-start lg:justify-end">
                  {ev.thumbnail_path && (
                    <button
                      type="button"
                      onClick={() => setInspectEvent(ev)}
                      class="h-8 inline-flex items-center justify-center gap-1.5 px-3 rounded-lg text-xs font-semibold border border-sky-500/40 text-sky-700 dark:text-sky-300 hover:bg-sky-500/10 cursor-pointer"
                    >
                      <Eye class="w-3.5 h-3.5 shrink-0" />
                      <span>{t('viewSnapshotBboxBtn')}</span>
                    </button>
                  )}

                  {ev.offsite_sync_status === 'failed' && (
                    <button
                      type="button"
                      disabled={retryingId === ev.id}
                      onClick={() => handleRetryOffsite(ev)}
                      class="h-8 inline-flex items-center justify-center gap-1.5 px-3 rounded-lg text-xs font-semibold border border-amber-500/40 text-amber-700 dark:text-amber-300 hover:bg-amber-500/10 cursor-pointer"
                    >
                      <RefreshCw class="w-3.5 h-3.5 shrink-0" />
                      <span>{t('retryOffsiteBtn')}</span>
                    </button>
                  )}

                  <button
                    type="button"
                    onClick={() => handlePin(ev)}
                    class={`h-8 inline-flex items-center justify-center gap-1.5 px-3 rounded-lg text-xs font-semibold border transition cursor-pointer ${
                      ev.is_pinned
                        ? 'bg-violet-600 text-white border-violet-600'
                        : 'border-slate-200 dark:border-emerald-950/60 text-slate-700 dark:text-slate-200 hover:border-violet-500'
                    }`}
                  >
                    {ev.is_pinned ? `🔓 ${t('unpinClip')}` : `📌 ${t('pinEventSegment')}`}
                  </button>
                  <button
                    type="button"
                    onClick={() => handleJumpTimeline(ev)}
                    class="h-8 inline-flex items-center justify-center gap-1.5 px-3 rounded-lg text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 transition cursor-pointer"
                  >
                    {t('jumpToPlayback')} →
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {inspectEvent && (
        <div
          class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
          onClick={() => setInspectEvent(null)}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="event-inspect-modal-title"
            onClick={(e) => e.stopPropagation()}
            class="w-full max-w-3xl max-h-[90dvh] overflow-y-auto rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] p-4 shadow-xl space-y-3"
          >
            <div class="flex items-center justify-between gap-2">
              <div
                id="event-inspect-modal-title"
                class="font-bold text-sm text-slate-900 dark:text-white truncate"
              >
                {t('eventDetailModalTitle')} — {inspectEvent.label}
              </div>
              <button
                type="button"
                onClick={() => setInspectEvent(null)}
                aria-label={t('close')}
                class="p-1.5 rounded-lg text-slate-500 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
              >
                <X class="w-4 h-4" />
              </button>
            </div>

            <div class="relative w-full overflow-hidden rounded-xl bg-black">
              {inspectImgFailed ? (
                <div class="py-12 px-4 text-center text-xs text-slate-400">
                  {t('thumbnailUnavailable')}
                </div>
              ) : (
                <img
                  src={`/api/v1/events/${inspectEvent.id}/thumbnail.jpg`}
                  alt={inspectEvent.label}
                  onError={() => setInspectImgFailed(true)}
                  class="w-full h-auto block"
                />
              )}
              {inspectBoxes.length > 0 && (
                <svg
                  viewBox="0 0 1000 1000"
                  preserveAspectRatio="none"
                  class="absolute inset-0 w-full h-full pointer-events-none"
                >
                  {inspectBoxes.map((b, idx) => {
                    const x = Math.round((b.x_min || 0) * 1000);
                    const y = Math.round((b.y_min || 0) * 1000);
                    const w = Math.max(8, Math.round(((b.x_max || 0) - (b.x_min || 0)) * 1000));
                    const h = Math.max(8, Math.round(((b.y_max || 0) - (b.y_min || 0)) * 1000));
                    const tag = `${b.label} ${Math.round((b.confidence || 0) * 100)}%`;
                    return (
                      <g key={idx}>
                        <rect
                          x={x}
                          y={y}
                          width={w}
                          height={h}
                          fill="none"
                          stroke="#10b981"
                          stroke-width="4"
                        />
                        <rect
                          x={x}
                          y={Math.max(0, y - 28)}
                          width={Math.max(90, tag.length * 14)}
                          height="28"
                          fill="#10b981"
                        />
                        <text
                          x={x + 6}
                          y={Math.max(18, y - 8)}
                          fill="#ffffff"
                          font-size="20"
                          font-weight="bold"
                        >
                          {tag}
                        </text>
                      </g>
                    );
                  })}
                </svg>
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
