import { Star } from 'lucide-preact';
import { formatBytes } from '../utils/formatters.js';
import { t } from '../state/appStore.js';
import { StatusBadge } from './StatusBadge.jsx';

export function DiskSafetyBar({ volume, onPrune, isAdmin }) {
  const total = volume.total_bytes || 1;
  const used = Math.max(0, total - (volume.free_bytes || 0));
  const usedPct = Math.min(100, Math.max(0, (used / total) * 100));
  const floorLinePct = Math.min(95, Math.max(5, 100 - volume.min_free_percent));

  return (
    <div class="p-4 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50/70 dark:bg-white/[0.02] space-y-2.5">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="min-w-0">
          <div class="flex items-center gap-2 flex-wrap">
            <span class="font-semibold text-sm text-slate-900 dark:text-white">{volume.name}</span>
            {volume.is_default && (
              <span class="inline-flex items-center gap-1 text-[11px] font-bold px-2 py-0.5 rounded-md bg-emerald-500 text-white shadow-xs">
                <Star class="w-3 h-3 fill-current" />
                {t.value('defaultVolumeBadge')}
              </span>
            )}
            <StatusBadge status={volume.status} />
            <span
              class={`text-[11px] font-medium px-2 py-0.5 rounded-md ${
                volume.meta_valid
                  ? 'bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
                  : 'bg-rose-500/10 text-rose-700 dark:text-rose-300'
              }`}
            >
              {volume.meta_valid ? t.value('metaValid') : t.value('metaMissing')}
            </span>
          </div>
          <div class="text-xs text-slate-500 dark:text-slate-400 break-all mt-0.5">
            {volume.mount_path}
          </div>
        </div>
        {isAdmin && (
          <button
            type="button"
            onClick={() => onPrune(volume.id)}
            class="h-8 px-3 rounded-lg text-xs font-semibold border border-slate-300 dark:border-slate-700 hover:bg-slate-200/60 dark:hover:bg-white/10 transition-colors shrink-0 cursor-pointer"
          >
            {t.value('pruneNow')}
          </button>
        )}
      </div>

      <div class="relative h-3 w-full rounded-full bg-slate-200 dark:bg-slate-800 overflow-hidden">
        <div
          class={`h-full transition-[width] ${
            volume.safety_floor_reached ? 'bg-rose-500' : 'bg-brand-500'
          }`}
          style={{ width: `${usedPct.toFixed(1)}%` }}
        />
        <div
          title={`${t.value('safetyFloorLabel')}: ${volume.min_free_percent}%`}
          class="absolute top-0 bottom-0 w-0.5 bg-amber-500"
          style={{ left: `${floorLinePct.toFixed(1)}%` }}
        />
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-600 dark:text-slate-400 tabular-nums">
        <span>
          {formatBytes(used)} / {formatBytes(volume.total_bytes)} ({volume.free_percent.toFixed(1)}% free)
        </span>
        <span class={volume.safety_floor_reached ? 'text-rose-600 dark:text-rose-400 font-semibold' : ''}>
          {volume.safety_floor_reached
            ? t.value('safetyFloorBreached')
            : `${t.value('safetyFloorLabel')}: ${volume.min_free_percent}%`}
        </span>
      </div>
    </div>
  );
}
