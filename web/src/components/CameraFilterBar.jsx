import { Search, X } from 'lucide-preact';
import { t } from '../state/appStore.js';

export const CAMERA_STATUS_FILTERS = ['all', 'online', 'offline'];
// Shared across Live View / Cameras so switching pages keeps the user's context.
export const sharedCameraFilter = { query: '', status: 'all' };

export function cameraMatchesFilter(cam, query, statusFilter) {
  const status = cam.runtime?.status || cam.status || '';
  const isOnline = status === 'online' || status === 'recording';
  if (statusFilter === 'online' && !isOnline) return false;
  if (statusFilter === 'offline' && isOnline) return false;
  const q = (query || '').trim().toLowerCase();
  if (!q) return true;
  const haystack = [cam.name, cam.ip_address, cam.brand, cam.model]
    .filter(Boolean)
    .join(' ')
    .toLowerCase();
  return q.split(/\s+/).every((word) => haystack.includes(word));
}

export function CameraFilterBar({ query, onQuery, statusFilter, onStatusFilter, total, shown }) {
  const labels = {
    all: t.value('filterAllStatuses'),
    online: t.value('statusOnline'),
    offline: t.value('statusOffline'),
  };
  const hasFilter = Boolean(query) || statusFilter !== 'all';
  return (
    <div class="flex flex-wrap items-center gap-2">
      <label class="relative flex-1 min-w-[180px] max-w-sm">
        <Search class="w-4 h-4 absolute left-3 top-1/2 -translate-y-1/2 text-slate-400 pointer-events-none" />
        <input
          type="search"
          value={query}
          onInput={(e) => onQuery(e.currentTarget.value)}
          placeholder={t.value('searchCamerasPlaceholder')}
          aria-label={t.value('searchCamerasPlaceholder')}
          class="w-full h-11 pl-10 pr-10 rounded-2xl text-base sm:text-sm bg-white dark:bg-[#111a15] border border-slate-200 dark:border-emerald-950/60 text-slate-800 dark:text-slate-100 placeholder:text-slate-400 focus:outline-none focus:ring-2 focus:ring-emerald-500/50 focus:border-emerald-500/60 transition"
        />
        {query && (
          <button
            type="button"
            aria-label={t.value('clearFiltersBtn')}
            onClick={() => onQuery('')}
            class="absolute right-1 top-1/2 -translate-y-1/2 w-9 h-9 inline-flex items-center justify-center rounded-lg text-slate-400 hover:text-slate-700 dark:hover:text-white hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
          >
            <X class="w-3.5 h-3.5" />
          </button>
        )}
      </label>
      <div
        role="group"
        aria-label={t.value('filterStatus')}
        class="h-11 inline-flex items-center rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] p-0.5"
      >
        {CAMERA_STATUS_FILTERS.map((id) => (
          <button
            key={id}
            type="button"
            aria-pressed={statusFilter === id}
            onClick={() => onStatusFilter(id)}
            class={`h-full min-w-11 px-3 rounded-xl text-xs font-semibold transition cursor-pointer ${
              statusFilter === id
                ? id === 'offline'
                  ? 'bg-rose-600 text-white'
                  : 'bg-emerald-600 text-white'
                : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/5'
            }`}
          >
            {labels[id]}
          </button>
        ))}
      </div>
      {hasFilter && (
        <span class="text-[11px] font-medium text-slate-500 dark:text-slate-400 tabular-nums">
          {shown}/{total}
        </span>
      )}
    </div>
  );
}
