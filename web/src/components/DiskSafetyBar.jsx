import { AlertTriangle, Star } from 'lucide-preact';
import { formatBytes } from '../utils/formatters.js';
import { t } from '../state/appStore.js';
import { StatusBadge } from './StatusBadge.jsx';
import { StorageGrantBox } from './StorageGrantBox.jsx';

export function DiskSafetyBar({ volume, onPrune, isAdmin }) {
  const total = volume.total_bytes || 1;
  const used = Math.max(0, total - (volume.free_bytes || 0));
  const usedPct = Math.min(100, Math.max(0, (used / total) * 100));
  const minFreePct = volume.min_free_percent ?? 10;
  const freePct = volume.free_percent ?? 0;
  const floorLinePct = Math.min(95, Math.max(5, 100 - minFreePct));
  const showReadOnly = volume.writable === false && volume.status !== 'offline';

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
            {volume.is_external && (
              <span class="text-[11px] font-semibold px-2 py-0.5 rounded-md bg-sky-500/15 text-sky-700 dark:text-sky-300">
                {t.value('storageBadgeExternal')}
              </span>
            )}
            {volume.on_os_disk && (
              <span class="text-[11px] font-semibold px-2 py-0.5 rounded-md bg-amber-500/15 text-amber-700 dark:text-amber-300">
                {t.value('storageBadgeOsDisk')}
              </span>
            )}
            {volume.near_full && !volume.safety_floor_reached && (
              <span class="text-[11px] font-semibold px-2 py-0.5 rounded-md bg-rose-500/15 text-rose-700 dark:text-rose-300">
                {t.value('storageBadgeNearFull')}
              </span>
            )}
            {showReadOnly && (
              <span class="text-[11px] font-semibold px-2 py-0.5 rounded-md bg-slate-500/20 text-slate-700 dark:text-slate-300">
                {t.value('storageBadgeReadOnly')}
              </span>
            )}
            {volume.filesystem_type && (
              <span class="text-[11px] font-mono px-2 py-0.5 rounded-md bg-slate-200/80 dark:bg-white/10 text-slate-700 dark:text-slate-300">
                {volume.filesystem_type}
              </span>
            )}
            {volume.device_label && (
              <span class="text-[11px] px-2 py-0.5 rounded-md bg-emerald-500/10 text-emerald-700 dark:text-emerald-300">
                {t.value('storageLabelPrefix', { label: volume.device_label })}
              </span>
            )}
          </div>
          <div class="text-xs text-slate-500 dark:text-slate-400 break-all mt-0.5 font-mono">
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
            volume.safety_floor_reached
              ? 'bg-rose-500'
              : volume.near_full
                ? 'bg-amber-500'
                : 'bg-brand-500'
          }`}
          style={{ width: `${usedPct.toFixed(1)}%` }}
        />
        <div
          title={`${t.value('safetyFloorLabel')}: ${minFreePct}%`}
          class="absolute top-0 bottom-0 w-0.5 bg-amber-500"
          style={{ left: `${floorLinePct.toFixed(1)}%` }}
        />
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-600 dark:text-slate-400 tabular-nums">
        <span>
          {formatBytes(used)} / {formatBytes(volume.total_bytes)} ({freePct.toFixed(1)}%{' '}
          {t.value('storageFreeSuffix')})
        </span>
        <span
          class={
            volume.safety_floor_reached || volume.near_full
              ? 'text-rose-600 dark:text-rose-400 font-semibold'
              : ''
          }
        >
          {volume.safety_floor_reached
            ? t.value('safetyFloorBreached')
            : `${t.value('safetyFloorLabel')}: ${minFreePct}%`}
        </span>
      </div>

      {volume.on_os_disk && (
        <div class="flex items-start gap-2 px-3 py-2 rounded-lg border border-amber-500/35 bg-amber-500/10 text-amber-800 dark:text-amber-200 text-[11px]">
          <AlertTriangle class="w-3.5 h-3.5 shrink-0 mt-0.5 text-amber-500" />
          <span>{t.value('storageWarnOsDiskTitle')}</span>
        </div>
      )}

      {showReadOnly && volume.grant_command && <StorageGrantBox command={volume.grant_command} />}
    </div>
  );
}
