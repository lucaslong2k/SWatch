import { HelpHint } from '../components/HelpHint.jsx';
import { useEffect, useMemo, useState } from 'preact/hooks';
import {
  Calendar,
  ChevronDown,
  ChevronRight,
  Clock,
  Download,
  Layers,
  List,
  Pin,
  PinOff,
  RefreshCw,
} from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import {
  formatBytes,
  formatDateHeader,
  formatDateTimeMs,
  formatDurationLocale,
  formatDurationMs,
} from '../utils/formatters.js';
import { locale, playbackJumpTarget, pushToast, t } from '../state/appStore.js';
import { StatusBadge } from '../components/StatusBadge.jsx';
import { navigate } from '../utils/router.js';

function buildCodecSummary(items) {
  const tags = new Set();
  for (const seg of items) {
    const v = (seg.video_codec || 'h264').toUpperCase();
    const a = seg.audio_codec ? `+${seg.audio_codec.toUpperCase()}` : '';
    const res = seg.width && seg.height ? ` ${seg.width}x${seg.height}` : '';
    tags.add(`${v}${a}${res}`);
  }
  return Array.from(tags).slice(0, 2).join(', ');
}

function groupSegmentsByDayAndHour(segments, loc) {
  const dayMap = new Map();
  for (const seg of segments) {
    const d = new Date(seg.start_time_ms || 0);
    const yyyy = d.getFullYear();
    const mm = String(d.getMonth() + 1).padStart(2, '0');
    const dd = String(d.getDate()).padStart(2, '0');
    const dayKey = `${yyyy}-${mm}-${dd}`;
    const hour = d.getHours();
    const hourKey = `${dayKey}-${String(hour).padStart(2, '0')}`;

    if (!dayMap.has(dayKey)) {
      dayMap.set(dayKey, {
        dayKey,
        dayLabel: formatDateHeader(d, loc),
        hours: new Map(),
      });
    }
    const dayEntry = dayMap.get(dayKey);
    if (!dayEntry.hours.has(hourKey)) {
      const startHr = String(hour).padStart(2, '0');
      const endHr = String((hour + 1) % 24).padStart(2, '0');
      dayEntry.hours.set(hourKey, {
        hourKey,
        hour,
        hourRange: `${startHr}:00 – ${endHr}:00`,
        items: [],
      });
    }
    dayEntry.hours.get(hourKey).items.push(seg);
  }

  return Array.from(dayMap.values())
    .sort((a, b) => b.dayKey.localeCompare(a.dayKey))
    .map((day) => {
      const hours = Array.from(day.hours.values())
        .sort((a, b) => b.hour - a.hour)
        .map((slot) => {
          const totalDurationMs = slot.items.reduce((s, i) => s + (i.duration_ms || 0), 0);
          const totalBytes = slot.items.reduce((s, i) => s + (i.size_bytes || 0), 0);
          const recoveredCount = slot.items.filter((i) => i.status === 'recovered').length;
          const pinnedCount = slot.items.filter((i) => i.is_pinned).length;
          const coveragePct = Math.min(100, Math.max(0, (totalDurationMs / 3_600_000) * 100));
          return {
            ...slot,
            totalDurationMs,
            totalBytes,
            recoveredCount,
            pinnedCount,
            coveragePct,
            codecSummary: buildCodecSummary(slot.items),
          };
        });
      return { ...day, hours };
    });
}

function SegmentsTable({ segments, loc, onTogglePin, onViewTimeline }) {
  return (
    <div class="overflow-x-auto">
      <table class="w-full text-xs text-left">
        <thead>
          <tr class="border-b border-slate-200 dark:border-slate-800 text-slate-500">
            <th class="px-4 py-2.5">{t.value('recColCamera')}</th>
            <th class="px-4 py-2.5">{t.value('recColStart')}</th>
            <th class="px-4 py-2.5">{t.value('recColCodec')}</th>
            <th class="px-4 py-2.5">{t.value('recColDuration')}</th>
            <th class="px-4 py-2.5">{t.value('recColSize')}</th>
            <th class="px-4 py-2.5">{t.value('recColStatus')}</th>
            <th class="px-4 py-2.5 text-right">{t.value('recColActions')}</th>
          </tr>
        </thead>
        <tbody>
          {segments.map((seg) => (
            <tr
              key={seg.id}
              class="border-b border-slate-100 dark:border-slate-800/60 hover:bg-slate-50 dark:hover:bg-white/[0.02]"
            >
              <td class="px-4 py-2.5 font-semibold whitespace-nowrap">{seg.camera_name}</td>
              <td class="px-4 py-2.5 whitespace-nowrap">
                {formatDateTimeMs(seg.start_time_ms, loc)}
              </td>
              <td class="px-4 py-2.5 whitespace-nowrap">
                {(seg.video_codec || 'h264').toUpperCase()}
                {seg.audio_codec ? `+${seg.audio_codec.toUpperCase()}` : ''} • {seg.width || 0}x
                {seg.height || 0}
              </td>
              <td class="px-4 py-2.5 whitespace-nowrap tabular-nums">{formatDurationMs(seg.duration_ms, loc)}</td>
              <td class="px-4 py-2.5 whitespace-nowrap tabular-nums">{formatBytes(seg.size_bytes)}</td>
              <td class="px-4 py-2.5 whitespace-nowrap">
                <StatusBadge status={seg.status} />
              </td>
              <td class="px-4 py-2.5 text-right whitespace-nowrap space-x-2">
                <button
                  type="button"
                  onClick={() => onViewTimeline(seg)}
                  class="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-emerald-500/40 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 cursor-pointer"
                >
                  <Clock class="w-3 h-3" />
                  <span>{t.value('viewOnTimelineBtn')}</span>
                </button>
                <button
                  type="button"
                  onClick={() => onTogglePin(seg)}
                  class="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-slate-300 dark:border-slate-700 cursor-pointer"
                >
                  {seg.is_pinned ? (
                    <PinOff class="w-3 h-3 text-amber-500" />
                  ) : (
                    <Pin class="w-3 h-3" />
                  )}
                  <span>{seg.is_pinned ? t.value('unpinClip') : t.value('pinClip')}</span>
                </button>
                <a
                  href={`/api/v1/recordings/segments/${seg.id}/download`}
                  class="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-brand-500 text-white hover:bg-brand-600"
                >
                  <Download class="w-3 h-3" />
                  <span>{t.value('downloadMp4')}</span>
                </a>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function RecordingsListPage() {
  const [cameras, setCameras] = useState([]);
  const [segments, setSegments] = useState([]);
  const [cameraFilter, setCameraFilter] = useState('');
  const [statusFilter, setStatusFilter] = useState('all');
  const [viewMode, setViewMode] = useState('grouped');
  const [expandedHours, setExpandedHours] = useState({});
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');

  const loadSegments = async () => {
    setLoading(true);
    setLoadError('');
    try {
      const qs = new URLSearchParams({ limit: '200' });
      if (cameraFilter) qs.set('camera_id', cameraFilter);
      if (statusFilter !== 'all') qs.set('status', statusFilter);
      const [cams, segs] = await Promise.all([
        apiRequest('/api/v1/cameras'),
        apiRequest(`/api/v1/recordings/segments?${qs.toString()}`),
      ]);
      setCameras(cams || []);
      setSegments(segs?.items || []);
    } catch (err) {
      setLoadError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadSegments();
  }, [cameraFilter, statusFilter]);

  const groupedDays = useMemo(
    () => groupSegmentsByDayAndHour(segments, locale.value),
    [segments, locale.value],
  );

  const toggleHourSlot = (hourKey) => {
    setExpandedHours((prev) => ({
      ...prev,
      [hourKey]: !prev[hourKey],
    }));
  };

  const togglePin = async (seg) => {
    try {
      await apiRequest(`/api/v1/recordings/segments/${seg.id}/pin`, {
        method: 'POST',
        body: { is_pinned: !seg.is_pinned },
      });
      await loadSegments();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleViewTimeline = (seg) => {
    const streamType = seg.stream_type || 'main';
    playbackJumpTarget.value = {
      cameraId: seg.camera_id,
      tsMs: seg.start_time_ms,
      streamType,
    };
    navigate(`/timeline?cam=${seg.camera_id}&ts=${seg.start_time_ms}&stream=${encodeURIComponent(streamType)}`);
  };

  return (
    <div class="space-y-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white flex items-center gap-2">{t.value('recordingsTitle')} <HelpHint titleKey="helpRecordingsTitle" bodyKey="helpRecordingsBody" /></h1>
          <p class="text-xs text-slate-500 dark:text-slate-400">{t.value('recordingsSubtitle')}</p>
        </div>
        <button
          type="button"
          onClick={loadSegments}
          class="h-9 inline-flex items-center gap-1.5 px-3 rounded-xl text-xs font-semibold border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111a15] cursor-pointer"
        >
          <RefreshCw class="w-3.5 h-3.5" />
          <span>{t.value('refresh')}</span>
        </button>
      </div>

      <div class="flex flex-col sm:flex-row sm:flex-wrap items-stretch sm:items-center justify-between gap-3">
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
          <select
            id="recordings-filter-camera"
            name="camera_id"
            aria-label={t.value('filterCamera')}
            value={cameraFilter}
            onChange={(e) => setCameraFilter(e.target.value)}
            class="h-9 w-full sm:w-auto px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#111a15] text-xs"
          >
            <option value="">
              {t.value('filterCamera')}: {t.value('all')}
            </option>
            {cameras.map((c) => (
              <option key={c.id} value={c.id}>
                {c.name}
              </option>
            ))}
          </select>

          <select
            id="recordings-filter-status"
            name="status"
            aria-label={t.value('filterStatus')}
            value={statusFilter}
            onChange={(e) => setStatusFilter(e.target.value)}
            class="h-9 w-full sm:w-auto px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#111a15] text-xs"
          >
            <option value="all">
              {t.value('filterStatus')}: {t.value('all')}
            </option>
            <option value="completed">{t.value('statusCompleted')}</option>
            <option value="recovered">{t.value('statusRecovered')}</option>
            <option value="in_progress">{t.value('statusInProgress')}</option>
          </select>
        </div>

        <div class="grid grid-cols-2 sm:inline-flex h-9 rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111a15] p-0.5 gap-1">
          <button
            type="button"
            onClick={() => setViewMode('grouped')}
            class={`h-full inline-flex items-center justify-center gap-1.5 px-3 rounded-lg text-xs font-semibold transition cursor-pointer ${
              viewMode === 'grouped'
                ? 'bg-brand-500 text-white'
                : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/5'
            }`}
          >
            <Layers class="w-3.5 h-3.5 shrink-0" />
            <span class="truncate">{t.value('viewGroupedHourly')}</span>
          </button>
          <button
            type="button"
            onClick={() => setViewMode('flat')}
            class={`h-full inline-flex items-center justify-center gap-1.5 px-3 rounded-lg text-xs font-semibold transition cursor-pointer ${
              viewMode === 'flat'
                ? 'bg-brand-500 text-white'
                : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/5'
            }`}
          >
            <List class="w-3.5 h-3.5 shrink-0" />
            <span class="truncate">{t.value('viewDetailedFlat')}</span>
          </button>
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
            onClick={loadSegments}
            class="h-8 px-3 rounded-lg bg-rose-600 text-white font-semibold hover:bg-rose-700 cursor-pointer"
          >
            {t.value('retryBtn')}
          </button>
        </div>
      )}

      {loading && segments.length === 0 ? (
        <div class="p-8 text-center text-sm text-slate-500">{t.value('loadingLabel')}</div>
      ) : segments.length === 0 ? (
        <div class="rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] p-8 text-center text-sm text-slate-500">
          {t.value('noSegments')}
        </div>
      ) : viewMode === 'flat' ? (
        <div class="rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] overflow-hidden">
          <SegmentsTable
            segments={segments}
            loc={locale.value}
            onTogglePin={togglePin}
            onViewTimeline={handleViewTimeline}
          />
        </div>
      ) : (
        <div class="space-y-5">
          {groupedDays.map((day) => (
            <div key={day.dayKey} class="space-y-2.5">
              <div class="flex items-center gap-2 text-xs font-bold uppercase tracking-wide text-slate-500 dark:text-slate-400 px-1">
                <Calendar class="w-3.5 h-3.5 text-brand-500" />
                <span>{day.dayLabel}</span>
                <span class="text-[11px] font-normal text-slate-400">
                  ({day.hours.length} {t.value('hourSlotsSuffix')})
                </span>
              </div>

              <div class="space-y-2.5">
                {day.hours.map((slot) => {
                  const isOpen = Boolean(expandedHours[slot.hourKey]);
                  return (
                    <div
                      key={slot.hourKey}
                      class="rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] overflow-hidden"
                    >
                      <button
                        type="button"
                        onClick={() => toggleHourSlot(slot.hourKey)}
                        aria-expanded={isOpen}
                        class="w-full px-4 py-3 flex flex-col gap-2.5 text-left hover:bg-slate-50 dark:hover:bg-white/[0.02] transition"
                      >
                        <div class="flex flex-wrap items-center justify-between gap-2">
                          <div class="flex flex-wrap items-center gap-2 min-w-0">
                            {isOpen ? (
                              <ChevronDown class="w-4 h-4 text-brand-500 shrink-0" />
                            ) : (
                              <ChevronRight class="w-4 h-4 text-slate-400 shrink-0" />
                            )}
                            <Clock class="w-3.5 h-3.5 text-brand-500 shrink-0" />
                            <span class="text-sm font-bold text-slate-900 dark:text-white">
                              {slot.hourRange}
                            </span>
                            <span class="text-xs text-slate-500 dark:text-slate-400">
                              • {slot.items.length} {t.value('segmentsCountLabel')} •{' '}
                              {formatDurationLocale(slot.totalDurationMs, locale.value)} •{' '}
                              {formatBytes(slot.totalBytes)}
                            </span>
                          </div>

                          <div class="flex flex-wrap items-center gap-2">
                            {slot.codecSummary && (
                              <span class="px-2 py-0.5 rounded-full text-[11px] font-semibold bg-slate-100 dark:bg-slate-800 text-slate-700 dark:text-slate-300">
                                {slot.codecSummary}
                              </span>
                            )}
                            {slot.recoveredCount > 0 && (
                              <span class="px-2 py-0.5 rounded-full text-[11px] font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300">
                                {slot.recoveredCount} {t.value('recRecoveredBadge')}
                              </span>
                            )}
                            <span class="text-[11px] font-semibold text-brand-600 dark:text-brand-400">
                              {isOpen ? t.value('collapseGroup') : t.value('expandGroup')}
                            </span>
                          </div>
                        </div>

                        <div class="flex items-center gap-3">
                          <div class="flex-1 h-1.5 rounded-full bg-slate-200 dark:bg-slate-800 overflow-hidden">
                            <div
                              class="h-full rounded-full bg-emerald-500 transition-all duration-300"
                              style={{ width: `${slot.coveragePct.toFixed(1)}%` }}
                            />
                          </div>
                          <span class="text-[11px] text-slate-400 shrink-0">
                            {t.value('hourSlotCoverage')}: {slot.coveragePct.toFixed(0)}%
                          </span>
                        </div>
                      </button>

                      {isOpen && (
                        <div class="border-t border-slate-200 dark:border-slate-800">
                          <SegmentsTable
                            segments={slot.items}
                            loc={locale.value}
                            onTogglePin={togglePin}
                            onViewTimeline={handleViewTimeline}
                          />
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
