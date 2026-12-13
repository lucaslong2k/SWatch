import { useEffect } from 'preact/hooks';
import { AlertTriangle, ArrowUpCircle, BatteryWarning, HardDrive, Thermometer } from 'lucide-preact';
import {
  authUser,
  hardwareHealth,
  locale,
  overviewData,
  refreshHardwareHealth,
  t,
  updateStatus,
} from '../state/appStore.js';
import { startVisibilityAwareInterval } from '../utils/pollingScheduler.js';
import { navigate, pathForPage } from '../utils/router.js';
import { localizeSmartReport } from '../utils/statusLocalizer.js';

export function PowerAndDiskHealthBanner() {
  useEffect(() => {
    return startVisibilityAwareInterval(refreshHardwareHealth, 15000, {
      runImmediately: true,
      refreshOnVisible: true,
    });
  }, []);

  const hw = hardwareHealth.value;
  const vols = overviewData.value?.volumes || [];
  const upd = updateStatus.value;
  const isAdmin = authUser.value?.user?.role === 'admin';

  const alerts = [];
  if (isAdmin && (upd?.state === 'awaiting_confirmation' || upd?.state === 'docker_manual')) {
    alerts.push({
      id: 'system_update',
      level: 'info',
      icon: ArrowUpCircle,
      text: `${
        upd.state === 'docker_manual'
          ? t.value('updateDockerBannerTitle')
          : t.value('updateAwaitingBannerTitle')
      }: v${upd.latest_version || ''}`,
      targetPage: 'overview',
    });
  }
  if (hw?.has_battery && hw.ac_online === false) {
    alerts.push({
      id: 'ac_lost',
      level: 'warn',
      icon: BatteryWarning,
      text: `${t.value('acBatteryLabel')}${
        hw.battery_pct !== null && hw.battery_pct !== undefined ? ` (${hw.battery_pct}%)` : ''
      }${hw.eco_power_save ? ` • ${t.value('ecoPowerSaveActive')}` : ''}`,
      targetPage: 'health',
    });
  }
  if (hw?.thermal_warning && hw.cpu_temp_c != null) {
    alerts.push({
      id: 'thermal',
      level: 'crit',
      icon: Thermometer,
      text: `${t.value('cpuTempLabel')}: ${hw.cpu_temp_c}°C`,
      targetPage: 'health',
    });
  }
  for (const d of hw?.smart_disks || []) {
    if (d.status === 'warning' || d.status === 'failing') {
      alerts.push({
        id: `smart_${d.device}`,
        level: d.status === 'failing' ? 'crit' : 'warn',
        icon: HardDrive,
        text: `S.M.A.R.T ${d.device}: ${localizeSmartReport(d, locale.value)}`,
        targetPage: 'health',
      });
    }
  }
  for (const v of vols) {
    if (v.status === 'offline' || v.status === 'missing_meta') {
      alerts.push({
        id: `vol_off_${v.id}`,
        level: 'crit',
        icon: AlertTriangle,
        text: `${v.name}: ${t.value('volumeOfflineBadge')} (${v.mount_path})`,
        targetPage: 'storage',
      });
    } else if (v.status === 'full_paused' || v.safety_floor_reached) {
      alerts.push({
        id: `vol_full_${v.id}`,
        level: 'warn',
        icon: AlertTriangle,
        text: `${v.name}: ${t.value('safetyFloorBreached')}`,
        targetPage: 'storage',
      });
    }
  }

  if (alerts.length === 0) return null;

  return (
    <div class="space-y-1.5 mb-4">
      {alerts.map((al) => {
        const Icon = al.icon;
        const cls =
          al.level === 'crit'
            ? 'bg-rose-500/15 border-rose-500/40 text-rose-700 dark:text-rose-200'
            : al.level === 'info'
              ? 'bg-emerald-500/15 border-emerald-500/40 text-emerald-800 dark:text-emerald-200'
              : 'bg-amber-500/15 border-amber-500/40 text-amber-800 dark:text-amber-200';
        return (
          <button
            key={al.id}
            type="button"
            onClick={() => {
              navigate(pathForPage(al.targetPage));
            }}
            class={`w-full min-w-0 flex items-center gap-2 px-3.5 py-2.5 rounded-xl border text-xs font-semibold text-left transition hover:opacity-90 cursor-pointer ${cls}`}
          >
            <Icon class="w-4 h-4 shrink-0" />
            <span class="min-w-0 flex-1 break-words sm:truncate">{al.text}</span>
          </button>
        );
      })}
    </div>
  );
}
