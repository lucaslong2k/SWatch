import { useEffect, useState } from 'preact/hooks';
import {
  Activity,
  Battery,
  BatteryCharging,
  BatteryWarning,
  Cpu,
  HardDrive,
  RefreshCw,
  Save,
  Thermometer,
} from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { formatDateTimeMs } from '../utils/formatters.js';
import { startVisibilityAwareInterval } from '../utils/pollingScheduler.js';
import { localizeSmartReport } from '../utils/statusLocalizer.js';
import { authUser, hardwareHealth, locale, pushToast, refreshHardwareHealth, t } from '../state/appStore.js';

function MiniSparkline({ values, color = '#10b981', maxVal = 100 }) {
  if (!values || values.length < 2) {
    return <div class="h-16 flex items-center justify-center text-[11px] text-slate-400">—</div>;
  }
  const w = 320;
  const h = 64;
  const top = Math.max(maxVal, ...values, 1);
  const pts = values
    .map((v, i) => {
      const x = (i / (values.length - 1)) * w;
      const y = h - (Math.max(0, v) / top) * (h - 6) - 3;
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(' ');
  return (
    <svg viewBox={`0 0 ${w} ${h}`} class="w-full h-16 overflow-visible">
      <polyline fill="none" stroke={color} strokeWidth="2" points={pts} strokeLinejoin="round" />
    </svg>
  );
}

export function HealthPage() {
  const isAdmin = authUser.value?.user?.role === 'admin';
  const [samples, setSamples] = useState([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [scanning, setScanning] = useState(false);
  const [lowBatPct, setLowBatPct] = useState('10');
  const [ecoAuto, setEcoAuto] = useState(true);
  const [retentionDays, setRetentionDays] = useState('7');
  const [savingSettings, setSavingSettings] = useState(false);

  const loadAll = async () => {
    setLoading(true);
    setLoadError('');
    try {
      const [hwRes, histRes] = await Promise.all([
        apiRequest('/api/v1/health/hardware'),
        apiRequest('/api/v1/health/history?hours=24'),
      ]);
      hardwareHealth.value = hwRes;
      setSamples(histRes?.samples || []);
      if (isAdmin) {
        const s = await apiRequest('/api/v1/settings');
        if (s) {
          setLowBatPct(String(s.low_battery_pct ?? 10));
          setEcoAuto(Boolean(s.eco_mode_auto ?? true));
          setRetentionDays(String(s.health_retention_days ?? 7));
        }
      }
    } catch (err) {
      setLoadError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadAll();
    return startVisibilityAwareInterval(
      () => {
        apiRequest('/api/v1/health/history?hours=24')
          .then((histRes) => setSamples(histRes?.samples || []))
          .catch(() => {});
      },
      30000,
      { runImmediately: false, refreshOnVisible: true },
    );
  }, []);

  const handleSmartScan = async () => {
    setScanning(true);
    try {
      const res = await apiRequest('/api/v1/health/smart-scan', {
        method: 'POST',
        timeoutMs: 30_000,
      });
      if (hardwareHealth.value) {
        hardwareHealth.value = { ...hardwareHealth.value, smart_disks: res?.smart_disks || [] };
      } else {
        await refreshHardwareHealth();
      }
      pushToast(t.value('smartScanDoneToast'), 'info');
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setScanning(false);
    }
  };

  const handleSaveSettings = async (e) => {
    e.preventDefault();
    setSavingSettings(true);
    try {
      await apiRequest('/api/v1/settings', {
        method: 'PUT',
        body: {
          low_battery_pct: Math.min(50, Math.max(5, Number(lowBatPct || 10))),
          eco_mode_auto: Boolean(ecoAuto),
          health_retention_days: Math.min(90, Math.max(1, Number(retentionDays || 7))),
        },
      });
      pushToast(t.value('healthSettingsSavedToast'), 'info');
      await refreshHardwareHealth();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setSavingSettings(false);
    }
  };

  const hw = hardwareHealth.value || {};
  const BatteryIcon = !hw.has_battery
    ? Battery
    : hw.ac_online
      ? BatteryCharging
      : (hw.battery_pct ?? 100) <= Number(lowBatPct || 10)
        ? BatteryWarning
        : Battery;

  const cpuSeries = samples.map((s) => s.cpu_usage_pct);
  const ramSeries = samples.map((s) => s.mem_used_mb);

  return (
    <div class="space-y-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white flex items-center gap-2">
            <Activity class="w-5 h-5 text-brand-500 shrink-0" />
            <span>{t.value('healthPageTitle')}</span>
          </h1>
          <p class="text-xs text-slate-500 dark:text-slate-400">{t.value('healthPageSubtitle')}</p>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={loadAll}
            class="h-9 inline-flex items-center gap-1.5 px-3 rounded-xl text-xs font-medium border border-slate-200 dark:border-slate-800 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
          >
            <RefreshCw class="w-3.5 h-3.5" />
            <span>{t.value('refresh')}</span>
          </button>
          {isAdmin && (
            <button
              type="button"
              onClick={handleSmartScan}
              disabled={scanning}
              class="h-9 inline-flex items-center gap-1.5 px-3.5 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 disabled:opacity-60 cursor-pointer"
            >
              <HardDrive class="w-3.5 h-3.5" />
              <span>{scanning ? t.value('smartScanning') : t.value('smartScanNow')}</span>
            </button>
          )}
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
            onClick={loadAll}
            class="h-8 px-3 rounded-lg bg-rose-600 text-white font-semibold hover:bg-rose-700 cursor-pointer"
          >
            {t.value('retryBtn')}
          </button>
        </div>
      )}

      {loading && !hardwareHealth.value && (
        <div class="p-6 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] text-xs text-slate-500">
          {t.value('loadingLabel')}
        </div>
      )}

      {/* Top hardware status cards */}
      <div class="grid grid-cols-1 md:grid-cols-3 gap-4">
        <div class="p-4 sm:p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-2 min-w-0">
          <div class="flex items-center justify-between text-xs text-slate-500">
            <span>{t.value('powerUpsTitle')}</span>
            <BatteryIcon
              class={`w-4 h-4 ${
                hw.ac_online === false ? 'text-amber-500' : 'text-emerald-500'
              }`}
            />
          </div>
          <div class="text-base font-bold text-slate-900 dark:text-white tabular-nums">
            {!hw.has_battery
              ? t.value('noBatteryHost')
              : hw.ac_online
                ? `${t.value('acOnlineLabel')}${hw.battery_pct != null ? ` (${hw.battery_pct}%)` : ''}`
                : `${t.value('acBatteryLabel')}${hw.battery_pct != null ? ` (${hw.battery_pct}%)` : ''}`}
          </div>
          <div
            class={`inline-flex px-2 py-0.5 rounded-full text-[11px] font-semibold ${
              hw.eco_power_save
                ? 'bg-amber-500/15 text-amber-700 dark:text-amber-300'
                : 'bg-emerald-500/15 text-emerald-700 dark:text-emerald-300'
            }`}
          >
            {hw.eco_power_save ? t.value('ecoPowerSaveActive') : t.value('ecoPowerSaveInactive')}
          </div>
        </div>

        <div class="p-4 sm:p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-2 min-w-0">
          <div class="flex items-center justify-between text-xs text-slate-500">
            <span>{t.value('cpuTempLabel')}</span>
            <Thermometer
              class={`w-4 h-4 ${hw.thermal_warning ? 'text-rose-500' : 'text-emerald-500'}`}
            />
          </div>
          <div class="text-2xl font-bold text-slate-900 dark:text-white tabular-nums">
            {hw.cpu_temp_c != null ? `${hw.cpu_temp_c}°C` : t.value('notAvailableShort')}
          </div>
          <div class="text-xs text-slate-500 break-words">
            {hw.emergency_flushed_at_ms
              ? `${t.value('emergencyFlushLabel')}: ${formatDateTimeMs(hw.emergency_flushed_at_ms, locale.value)}`
              : t.value('hostThermalSensorLabel')}
          </div>
        </div>

        <div class="p-4 sm:p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-2 min-w-0">
          <div class="flex items-center justify-between text-xs text-slate-500">
            <span>{t.value('healthHistory24hTitle')}</span>
            <Cpu class="w-4 h-4 text-brand-500" />
          </div>
          <MiniSparkline values={cpuSeries} color="#10b981" maxVal={100} />
          <div class="text-[11px] text-slate-500 tabular-nums">
            {t.value('healthSamplesSummary', {
              count: samples.length,
              ram: ramSeries.length > 0 ? `${Math.round(ramSeries[ramSeries.length - 1])} MB` : '—',
            })}
          </div>
        </div>
      </div>

      {/* S.M.A.R.T Physical Disks */}
      <div class="rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] overflow-hidden">
        <div class="px-5 py-3.5 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center justify-between gap-2">
          <h2 class="font-bold text-sm text-slate-900 dark:text-white">
            {t.value('smartDiskTableTitle')}
          </h2>
          <span class="text-xs text-slate-500 tabular-nums">
            {t.value('smartDiskCount', { count: (hw.smart_disks || []).length })}
          </span>
        </div>
        {(hw.smart_disks || []).length === 0 ? (
          <div class="p-6 text-center text-xs text-slate-500">{t.value('smartUnavailableMsg')}</div>
        ) : (
          <div class="overflow-x-auto">
            <table class="w-full text-xs text-left">
              <thead>
                <tr class="border-b border-slate-200 dark:border-slate-800 text-slate-500">
                  <th class="px-4 py-2.5">{t.value('smartColDevice')}</th>
                  <th class="px-4 py-2.5">{t.value('smartColModel')}</th>
                  <th class="px-4 py-2.5">{t.value('smartColStatus')}</th>
                  <th class="px-4 py-2.5">{t.value('smartColTemp')}</th>
                  <th class="px-4 py-2.5">{t.value('smartColPowerOn')}</th>
                  <th class="px-4 py-2.5">{t.value('smartColNote')}</th>
                </tr>
              </thead>
              <tbody>
                {hw.smart_disks.map((d) => (
                  <tr
                    key={d.device}
                    class="border-b border-slate-100 dark:border-slate-800/60"
                  >
                    <td class="px-4 py-2.5 font-mono font-semibold whitespace-nowrap">{d.device}</td>
                    <td class="px-4 py-2.5 whitespace-nowrap">{d.model || '—'}</td>
                    <td class="px-4 py-2.5 whitespace-nowrap">
                      <span
                        class={`px-2 py-0.5 rounded-full text-[11px] font-semibold ${
                          d.status === 'passed'
                            ? 'bg-emerald-500/15 text-emerald-700 dark:text-emerald-300'
                            : d.status === 'warning'
                              ? 'bg-amber-500/15 text-amber-700 dark:text-amber-300'
                              : d.status === 'failing'
                                ? 'bg-rose-500/15 text-rose-700 dark:text-rose-300'
                                : 'bg-slate-500/15 text-slate-600 dark:text-slate-300'
                        }`}
                      >
                        {d.status === 'passed'
                          ? t.value('smartPassed')
                          : d.status === 'warning'
                            ? t.value('smartWarning')
                            : d.status === 'failing'
                              ? t.value('smartFailing')
                              : t.value('smartUnavailableStatus')}
                      </span>
                    </td>
                    <td class="px-4 py-2.5 whitespace-nowrap tabular-nums">{d.temp_c != null ? `${d.temp_c}°C` : '—'}</td>
                    <td class="px-4 py-2.5 whitespace-nowrap tabular-nums">
                      {d.power_on_hours != null ? `${d.power_on_hours}h` : '—'}
                    </td>
                    <td class="px-4 py-2.5 text-slate-500 max-w-xs truncate">
                      {d.reallocated_sectors != null
                        ? `${t.value('smartSectorsLabel', { count: d.reallocated_sectors })} • `
                        : ''}
                      {localizeSmartReport(d, locale.value)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      {/* Power & Watchdog Settings */}
      {isAdmin && (
        <form
          onSubmit={handleSaveSettings}
          class="p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-4"
        >
          <h2 class="font-bold text-sm text-slate-900 dark:text-white">
            {t.value('healthSettingsTitle')}
          </h2>
          <div class="grid grid-cols-1 sm:grid-cols-3 gap-4 text-xs">
            <div>
              <label htmlFor="health-low-bat" class="block font-medium mb-1 text-slate-500">
                {t.value('lowBatteryPctLabel')}
              </label>
              <input
                id="health-low-bat"
                name="low_battery_pct"
                type="number"
                min="5"
                max="50"
                value={lowBatPct}
                onInput={(e) => setLowBatPct(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label htmlFor="health-ret-days" class="block font-medium mb-1 text-slate-500">
                {t.value('healthRetentionDaysLabel')}
              </label>
              <input
                id="health-ret-days"
                name="health_retention_days"
                type="number"
                min="1"
                max="90"
                value={retentionDays}
                onInput={(e) => setRetentionDays(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div class="flex items-end pb-2">
              <label htmlFor="health-eco-auto" class="flex items-center gap-2 font-medium text-slate-700 dark:text-slate-300">
                <input
                  id="health-eco-auto"
                  name="eco_mode_auto"
                  type="checkbox"
                  checked={ecoAuto}
                  onChange={(e) => setEcoAuto(e.target.checked)}
                />
                <span>{t.value('ecoModeAutoLabel')}</span>
              </label>
            </div>
          </div>
          <div class="flex justify-end">
            <button
              type="submit"
              disabled={savingSettings}
              class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 disabled:opacity-60 cursor-pointer"
            >
              <Save class="w-3.5 h-3.5" />
              <span>{t.value('saveSettings')}</span>
            </button>
          </div>
        </form>
      )}
    </div>
  );
}
