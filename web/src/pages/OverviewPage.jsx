import { HelpHint } from '../components/HelpHint.jsx';
import { useEffect, useState } from 'preact/hooks';
import { ArrowUpCircle, Download, Monitor, Plus, RefreshCw, ShieldAlert, Video } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { formatBitrate, formatBytes, formatMbToGb } from '../utils/formatters.js';
import { startVisibilityAwareInterval } from '../utils/pollingScheduler.js';
import { navigate } from '../utils/router.js';
import {
  authUser,
  locale,
  overviewData,
  pushToast,
  refreshOverview,
  showBackupModal,
  t,
  updateStatus,
} from '../state/appStore.js';
import { CircularGaugeCard } from '../components/CircularGaugeCard.jsx';
import { StatusBadge } from '../components/StatusBadge.jsx';
import { DiskSafetyBar } from '../components/DiskSafetyBar.jsx';

export function OverviewPage() {
  const [applyingUpdate, setApplyingUpdate] = useState(false);

  const isAdmin = authUser.value?.user?.role === 'admin';
  const canManage = ['admin', 'operator'].includes(authUser.value?.user?.role);

  useEffect(() => {
    return startVisibilityAwareInterval(refreshOverview, 5000, {
      runImmediately: true,
      refreshOnVisible: true,
    });
  }, []);

  const upd = updateStatus.value;

  const handleApplyUpdate = async () => {
    setApplyingUpdate(true);
    try {
      const res = await apiRequest('/api/v1/system/update/apply', {
        method: 'POST',
        timeoutMs: 60_000,
      });
      updateStatus.value = res;
      pushToast(
        t.value('updateApplyingVersionToast', { version: res?.latest_version || '' }),
        'info',
      );
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setApplyingUpdate(false);
    }
  };

  const handlePrune = async (volumeId) => {
    try {
      const res = await apiRequest(`/api/v1/storage/volumes/${volumeId}/prune`, { method: 'POST' });
      pushToast(t.value('prunedSegmentsToast', { count: res.deleted_segments }), 'info');
      await refreshOverview();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const data = overviewData.value;
  const hw = data?.hardware;
  const cameras = data?.cameras || [];
  const volumes = data?.volumes || [];
  const activeCams = cameras.filter((c) => c.status === 'recording' || c.status === 'online').length;

  const cpuPct = data?.cpu_usage_pct ?? hw?.cpu_usage_pct ?? 0;
  const load1m = data?.load_avg_1m ?? hw?.load_avg_1m ?? 0;
  const processRssMb = data?.process_rss_mb ?? hw?.process_rss_mb ?? 0;
  const ramUsedMb = hw?.ram_used_mb ?? Math.max(0, (hw?.ram_total_mb || 0) - (hw?.ram_free_mb || 0));
  const ramUsedPct =
    hw?.ram_used_pct ?? (hw ? Math.max(0, Math.min(100, 100 - hw.ram_free_pct)) : 0);

  const storageTotalBytes =
    data?.storage_total_bytes ?? volumes.reduce((acc, v) => acc + (v.total_bytes || 0), 0);
  const storageUsedBytes =
    data?.storage_used_bytes ??
    volumes.reduce((acc, v) => acc + Math.max(0, (v.total_bytes || 0) - (v.free_bytes || 0)), 0);
  const storageUsedPct =
    data?.storage_used_pct ??
    (storageTotalBytes > 0 ? (storageUsedBytes / storageTotalBytes) * 100 : 0);
  const safetyFloorPct = volumes[0]?.min_free_percent ?? 10;

  const totalBitrateBps =
    (data?.total_bitrate_kbps ?? 0) * 1000 ||
    cameras.reduce((acc, c) => acc + (c.runtime?.bitrate_bps || 0), 0);
  const camOnlinePct = cameras.length > 0 ? (activeCams / cameras.length) * 100 : 100;

  return (
    <div class="space-y-6">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white flex items-center gap-2">{t.value('overviewTitle')} <HelpHint titleKey="helpOverviewTitle" bodyKey="helpOverviewBody" /></h1>
          <p class="text-sm text-slate-500 dark:text-slate-400 mt-1">{t.value('overviewSubtitle')}</p>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <button type="button" onClick={() => navigate('/live')}
            class="h-11 sw-primary inline-flex items-center gap-1.5 px-4 rounded-2xl text-xs font-bold text-white cursor-pointer">
            <Monitor class="w-4 h-4" /><span>{t.value('navLiveView')}</span>
          </button>
          {canManage && (
            <button type="button" onClick={() => navigate('/cameras?add=1')}
              class="h-11 inline-flex items-center gap-1.5 px-4 rounded-2xl text-xs font-bold border border-emerald-600/40 text-emerald-700 dark:text-emerald-300 bg-emerald-500/10 cursor-pointer">
              <Plus class="w-4 h-4" /><span>{t.value('addCameraWizard')}</span>
            </button>
          )}
          {isAdmin && (
            <button
              type="button"
              onClick={() => {
                showBackupModal.value = true;
              }}
              class="sm:hidden h-11 sw-primary inline-flex items-center gap-1.5 px-3 rounded-xl text-xs font-semibold bg-brand-500 text-white cursor-pointer"
            >
              <Download class="w-3.5 h-3.5" />
              <span>{t.value('backupRestoreBtn')}</span>
            </button>
          )}
          <button
            type="button"
            onClick={refreshOverview}
            class="h-11 inline-flex items-center gap-1.5 px-4 rounded-2xl text-xs font-bold border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111a15] cursor-pointer"
          >
            <RefreshCw class="w-3.5 h-3.5" />
            <span>{t.value('refresh')}</span>
          </button>
        </div>
      </div>

      {isAdmin &&
        upd &&
        (upd.status === 'Rejected' ||
          upd.status === 'RolledBack' ||
          upd.state === 'rejected' ||
          upd.state === 'rolled_back') && (
          <div class="p-4 sm:p-5 rounded-2xl border border-rose-500/60 bg-rose-500/15 space-y-1.5 min-w-0">
            <div class="flex flex-wrap items-center gap-2 text-sm font-bold text-rose-700 dark:text-rose-200">
              <ShieldAlert class="w-4 h-4 shrink-0" />
              <span class="break-words">
                {upd.status === 'Rejected' || upd.state === 'rejected'
                  ? t.value('updateRejectedBannerTitle')
                  : t.value('updateRolledBackBannerTitle')}
              </span>
            </div>
            {upd.last_error && (
              <p class="text-xs text-rose-800 dark:text-rose-200 break-words">{upd.last_error}</p>
            )}
            <p class="text-xs text-rose-700/80 dark:text-rose-300/80">
              {t.value('updateSecurityBannerHint')}
            </p>
          </div>
        )}

      {isAdmin &&
        upd &&
        (upd.state === 'awaiting_confirmation' ||
          upd.status === 'MajorAvailableManualOnly' ||
          upd.state === 'docker_manual') && (
        <div class="p-4 sm:p-5 rounded-2xl border border-emerald-500/40 bg-emerald-500/10 flex flex-col sm:flex-row sm:items-center justify-between gap-3 min-w-0">
          <div class="space-y-1 min-w-0 flex-1">
            <div class="flex flex-wrap items-center gap-2 text-sm font-bold text-emerald-800 dark:text-emerald-200">
              <ArrowUpCircle class="w-4 h-4 shrink-0" />
              <span class="break-words">
                {upd.state === 'docker_manual'
                  ? t.value('updateDockerBannerTitle')
                  : upd.status === 'MajorAvailableManualOnly'
                    ? t.value('updateMajorBannerTitle')
                    : t.value('updateAwaitingBannerTitle')}
                {`: v${upd.current_version} → v${upd.latest_version}`}
              </span>
              {upd.update_type && (
                <span class="px-2 py-0.5 rounded-full text-[10px] uppercase bg-emerald-600/20 border border-emerald-500/30">
                  {upd.update_type}
                </span>
              )}
            </div>
            {upd.has_db_migration && (
              <div class="text-xs font-semibold text-amber-700 dark:text-amber-300">
                {t.value('updateMigrationWarning')}
              </div>
            )}
            <p class="text-xs text-slate-700 dark:text-slate-200 whitespace-pre-line break-words">
              {(locale.value === 'en'
                ? upd.changelog_en || upd.changelog_vi
                : upd.changelog_vi || upd.changelog_en) || '—'}
            </p>
            {upd.state === 'docker_manual' && (
              <code class="block text-[11px] font-mono px-2.5 py-1.5 rounded-lg bg-black/20 break-all overflow-x-auto max-w-full">
                {t.value('updateDockerCmdHint')}
              </code>
            )}
          </div>
          {(upd.state === 'awaiting_confirmation' ||
            upd.status === 'MajorAvailableManualOnly') && (
            <button
              type="button"
              disabled={applyingUpdate}
              onClick={handleApplyUpdate}
              class="w-full sm:w-auto h-9 inline-flex items-center justify-center px-4 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-700 disabled:opacity-50 shrink-0 cursor-pointer"
            >
              {applyingUpdate ? t.value('updateApplying') : t.value('updateConfirmApplyBtn')}
            </button>
          )}
        </div>
      )}

      <div class="grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-4 gap-4">
        <CircularGaugeCard
          title={t.value('cpuLoadTitle')}
          percent={cpuPct}
          centerLabel={`${cpuPct.toFixed(1)}%`}
          centerSublabel="CPU"
          subtitle={
            hw
              ? t.value('cpuGaugeSubtitle', {
                  cores: hw.cpu_cores,
                  cap: hw.worker_concurrency_cap,
                  arch: hw.host_arch,
                  load: load1m.toFixed(2),
                })
              : '—'
          }
          badge={t.value('liveUpdating5s')}
        />

        <CircularGaugeCard
          title={t.value('ramUsageTitle')}
          percent={ramUsedPct}
          centerLabel={`${ramUsedPct.toFixed(1)}%`}
          centerSublabel="RAM"
          subtitle={hw ? `${formatMbToGb(ramUsedMb)} / ${formatMbToGb(hw.ram_total_mb)}` : '—'}
          badge={`SWatch: ${processRssMb.toFixed(1)} MB`}
        />

        <CircularGaugeCard
          title={t.value('storageUsageTitle')}
          percent={storageUsedPct}
          centerLabel={`${storageUsedPct.toFixed(1)}%`}
          centerSublabel={t.value('diskShortLabel')}
          subtitle={
            storageTotalBytes > 0
              ? `${formatBytes(storageUsedBytes)} / ${formatBytes(storageTotalBytes)}`
              : '—'
          }
          badge={`${t.value('safetyFloorLabel')}: ${safetyFloorPct}%`}
        />

        <CircularGaugeCard
          title={t.value('camerasRecordingTitle')}
          percent={camOnlinePct}
          colorMode="camera"
          centerLabel={`${activeCams}/${cameras.length}`}
          centerSublabel={t.value('liveShortLabel')}
          subtitle={formatBitrate(totalBitrateBps)}
          badge={`${data ? data.total_segments : 0} ${t.value('segmentsCountLabel')}`}
        />
      </div>

      <div class="sw-card p-4 sm:p-6 space-y-4">
        <h2 class="font-bold text-sm text-slate-900 dark:text-white">{t.value('camerasOnline')}</h2>
        {cameras.length === 0 ? (
          <div class="p-6 rounded-xl border border-dashed border-slate-300 dark:border-emerald-950/70 text-center space-y-2.5">
            <div class="w-10 h-10 mx-auto rounded-xl bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 flex items-center justify-center">
              <Video class="w-5 h-5" />
            </div>
            <div class="space-y-1 max-w-md mx-auto">
              <div class="text-sm font-semibold text-slate-900 dark:text-white">
                {t.value('noCameras')}
              </div>
              {canManage && (
                <p class="text-xs text-slate-500 dark:text-slate-400">
                  {t.value('addFirstCameraDesc')}
                </p>
              )}
            </div>
            {canManage && (
              <div class="pt-1">
                <button
                  type="button"
                  onClick={() => navigate('/cameras?add=1')}
                  class="h-11 sw-primary inline-flex items-center gap-1.5 px-5 rounded-2xl text-xs font-bold text-white hover:bg-brand-600 transition cursor-pointer"
                >
                  <Plus class="w-4 h-4" />
                  <span>{t.value('addFirstCameraBtn')}</span>
                </button>
              </div>
            )}
          </div>
        ) : (
          <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
            {[...cameras]
              .sort((a, b) => {
                const rank = (c) =>
                  c.status === 'recording' || c.status === 'online' ? 1 : 0;
                return rank(a) - rank(b) || String(a.name).localeCompare(String(b.name));
              })
              .map((cam) => (
              <button
                key={cam.id}
                type="button"
                onClick={() => navigate(`/live?cam=${cam.id}`)}
                class="w-full min-h-[72px] text-left p-3.5 rounded-2xl border border-slate-200/80 dark:border-emerald-300/10 bg-white/60 dark:bg-white/[0.03] shadow-sm hover:shadow-lg hover:-translate-y-0.5 hover:border-emerald-500/60 hover:bg-emerald-500/[0.05] focus:outline-none focus:ring-2 focus:ring-emerald-500/40 transition flex items-center justify-between gap-3 cursor-pointer"
              >
                <img
                  src={`/api/v1/streams/${cam.id}/snapshot.jpg`}
                  alt={t.value('snapshotThumbAlt')}
                  loading="lazy"
                  class="w-24 aspect-video object-cover rounded-xl ring-1 ring-black/10 dark:ring-white/10 bg-slate-200 dark:bg-slate-800 shrink-0 hidden sm:block"
                  onError={(e) => { e.currentTarget.style.display = 'none'; }}
                />
                <div class="min-w-0 flex-1">
                  <div class="flex items-center gap-2">
                    <span class="font-semibold text-sm truncate">{cam.name}</span>
                    <StatusBadge status={cam.status} />
                  </div>
                  <div class="text-xs text-slate-500 truncate mt-0.5">
                    {cam.ip_address} • {cam.brand} •{' '}
                    {cam.runtime?.video_codec ? cam.runtime.video_codec.toUpperCase() : '—'}{' '}
                    {cam.runtime?.audio_codec ? `+ ${cam.runtime.audio_codec.toUpperCase()} ` : ''}
                    {cam.runtime?.width ? `${cam.runtime.width}x${cam.runtime.height}` : ''}
                  </div>
                </div>
                <div class="text-right shrink-0">
                  <div class="text-xs font-semibold text-brand-600 dark:text-brand-400">
                    {formatBitrate(cam.runtime?.bitrate_bps || 0)}
                  </div>
                  <div class="text-[11px] text-slate-400">
                    {cam.record_mode === 'always'
                      ? t.value('modeAlways')
                      : cam.record_mode === 'events_only'
                        ? t.value('modeEvents')
                        : t.value('modeDisabled')}
                  </div>
                </div>
              </button>
            ))}
          </div>
        )}
      </div>

      <div class="sw-card p-4 sm:p-6 space-y-4">
        <h2 class="font-bold text-sm text-slate-900 dark:text-white">
          {t.value('storageVolumesTitle')}
        </h2>
        {!data ? (
          <div class="text-xs text-slate-500">{t.value('loadingLabel')}</div>
        ) : volumes.length === 0 ? (
          <div class="p-6 rounded-xl border border-dashed border-slate-300 dark:border-emerald-950/70 text-center space-y-2">
            <div class="text-xs font-semibold text-slate-700 dark:text-slate-300">
              {t.value('noStorageVolumes')}
            </div>
            {isAdmin && (
              <button
                type="button"
                onClick={() => navigate('/storage')}
                class="h-11 sw-primary inline-flex items-center gap-1.5 px-4 rounded-2xl text-xs font-bold text-white hover:bg-brand-600 cursor-pointer"
              >
                {t.value('addVolume')}
              </button>
            )}
          </div>
        ) : (
          <div class="space-y-3">
            {volumes.map((vol) => (
              <DiskSafetyBar key={vol.id} volume={vol} onPrune={handlePrune} isAdmin={isAdmin} />
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
