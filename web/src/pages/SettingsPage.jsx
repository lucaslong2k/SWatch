import { useEffect, useState } from 'preact/hooks';
import {
  ArrowUpCircle,
  Download,
  RefreshCw,
  Settings2,
  ShieldAlert,
  ShieldCheck,
} from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { formatDateTimeMs } from '../utils/formatters.js';
import { localizeUpdaterState } from '../utils/statusLocalizer.js';
import {
  authUser,
  locale,
  overviewData,
  pushToast,
  refreshOverview,
  refreshUpdateStatus,
  showBackupModal,
  t,
  updateStatus,
} from '../state/appStore.js';

export function SettingsPage() {
  const [settings, setSettings] = useState(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [savingSettings, setSavingSettings] = useState(false);
  const [savingPolicy, setSavingPolicy] = useState(false);
  const [proxiesText, setProxiesText] = useState('');
  const [prerecordSecs, setPrerecordSecs] = useState(6);
  const [ramLimitPct, setRamLimitPct] = useState(15);
  const [segmentDurationSecs, setSegmentDurationSecs] = useState(60);
  const [webrtcPublicIp, setWebrtcPublicIp] = useState('');
  const [webrtcUdpPortRange, setWebrtcUdpPortRange] = useState('50000-50100');
  const [updPolicy, setUpdPolicy] = useState('auto_apply');
  const [updCheckTimesText, setUpdCheckTimesText] = useState('00:00, 12:00');
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [applyingUpdate, setApplyingUpdate] = useState(false);

  const isAdmin = authUser.value?.user?.role === 'admin';
  const whepAvailable = Boolean(overviewData.value?.go2rtc_whep_available);

  useEffect(() => {
    if (!overviewData.value) {
      refreshOverview();
    }
  }, []);

  const loadSettings = () => {
    if (!isAdmin) {
      setLoading(false);
      return () => {};
    }
    let active = true;
    setLoading(true);
    setLoadError('');
    apiRequest('/api/v1/settings')
      .then((s) => {
        if (!active || !s) return;
        setSettings(s);
        setProxiesText((s.trusted_proxies || []).join('\n'));
        setPrerecordSecs(s.prerecord_secs);
        setRamLimitPct(s.prerecord_ram_limit_pct);
        setSegmentDurationSecs(s.segment_duration_secs ?? s.default_rotate_secs ?? 60);
        setWebrtcPublicIp(s.webrtc_public_ip || '');
        setWebrtcUdpPortRange(s.webrtc_udp_port_range || '50000-50100');
      })
      .catch((err) => {
        if (active) {
          setLoadError(err.message);
          pushToast(err.message, 'error');
        }
      })
      .finally(() => {
        if (active) setLoading(false);
      });

    if (!updateStatus.value) {
      refreshUpdateStatus();
    }
    return () => {
      active = false;
    };
  };

  useEffect(() => {
    return loadSettings();
  }, [isAdmin]);

  const upd = updateStatus.value;
  const updTimesKey = Array.isArray(upd?.check_times_local) ? upd.check_times_local.join(',') : '';
  useEffect(() => {
    if (upd) {
      const normalized = upd.policy === 'auto_patch' ? 'auto_apply' : upd.policy || 'auto_apply';
      setUpdPolicy(normalized);
      setUpdCheckTimesText(
        Array.isArray(upd.check_times_local) && upd.check_times_local.length > 0
          ? upd.check_times_local.join(', ')
          : '00:00, 12:00',
      );
    }
  }, [upd?.policy, updTimesKey]);

  const handleSaveSettings = async (e) => {
    e.preventDefault();
    setSavingSettings(true);
    try {
      const list = proxiesText
        .split('\n')
        .map((s) => s.trim())
        .filter(Boolean);
      const updated = await apiRequest('/api/v1/settings', {
        method: 'PUT',
        body: {
          trusted_proxies: list,
          prerecord_secs: Number(prerecordSecs),
          prerecord_ram_limit_pct: Number(ramLimitPct),
          segment_duration_secs: Number(segmentDurationSecs),
          webrtc_public_ip: webrtcPublicIp.trim(),
          webrtc_udp_port_range: webrtcUdpPortRange.trim() || '50000-50100',
        },
      });
      setSettings(updated);
      setSegmentDurationSecs(updated.segment_duration_secs ?? updated.default_rotate_secs ?? 60);
      pushToast(t.value('settingsSavedToast'), 'info');
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setSavingSettings(false);
    }
  };

  const handleCheckUpdates = async () => {
    setCheckingUpdate(true);
    try {
      const res = await apiRequest('/api/v1/system/update/check', {
        method: 'POST',
        timeoutMs: 30_000,
      });
      updateStatus.value = res;
      const stateLabel = localizeUpdaterState(res?.state || res?.status, locale.value);
      pushToast(
        res?.latest_version
          ? t.value('updateCheckVersionToast', {
              version: res.latest_version,
              state: stateLabel,
            })
          : t.value('updateCheckDoneToast'),
        'info',
      );
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setCheckingUpdate(false);
    }
  };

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

  const handleSaveUpdateSettings = async (e) => {
    e.preventDefault();
    setSavingPolicy(true);
    try {
      const checkTimes = updCheckTimesText
        .split(/[\s,;]+/)
        .map((s) => s.trim())
        .filter(Boolean);
      const res = await apiRequest('/api/v1/system/update/settings', {
        method: 'PUT',
        body: {
          policy: updPolicy,
          check_times: checkTimes,
        },
      });
      updateStatus.value = res;
      pushToast(t.value('updatePolicySavedToast'), 'info');
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setSavingPolicy(false);
    }
  };

  return (
    <div class="space-y-6">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white">
            {t.value('settingsPageTitle')}
          </h1>
          <p class="text-xs text-slate-500 dark:text-slate-400">
            {t.value('settingsPageSubtitle')}
          </p>
        </div>
        {isAdmin && (
          <button
            type="button"
            onClick={() => {
              showBackupModal.value = true;
            }}
            class="h-9 inline-flex items-center gap-1.5 px-3 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 transition-colors cursor-pointer"
          >
            <Download class="w-3.5 h-3.5 shrink-0" />
            <span>{t.value('backupRestoreBtn')}</span>
          </button>
        )}
      </div>

      {loadError && (
        <div
          role="alert"
          class="p-4 rounded-2xl border border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-200 flex flex-wrap items-center justify-between gap-2 text-xs font-medium"
        >
          <span>{loadError}</span>
          <button
            type="button"
            onClick={loadSettings}
            class="h-8 px-3 rounded-lg bg-rose-600 text-white font-semibold hover:bg-rose-700 cursor-pointer"
          >
            {t.value('retryBtn')}
          </button>
        </div>
      )}

      {loading && !settings && (
        <div class="p-6 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] text-xs text-slate-500">
          {t.value('loadingLabel')}
        </div>
      )}

      {isAdmin && settings && (
        <form
          onSubmit={handleSaveSettings}
          class="p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-4"
        >
          <div class="flex items-center gap-2 font-bold text-sm text-slate-900 dark:text-white">
            <Settings2 class="w-4 h-4 text-brand-500 shrink-0" />
            <span>{t.value('settingsTrustedProxies')}</span>
          </div>
          <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
            <div>
              <label
                htmlFor="sys-prerecord-secs"
                class="block text-xs font-medium mb-1 text-slate-500"
              >
                {t.value('prerecordSecs')}
              </label>
              <input
                id="sys-prerecord-secs"
                name="prerecord_secs"
                type="number"
                min="2"
                max="60"
                autoComplete="off"
                value={prerecordSecs}
                onInput={(e) => setPrerecordSecs(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label
                htmlFor="sys-ram-limit-pct"
                class="block text-xs font-medium mb-1 text-slate-500"
              >
                {t.value('prerecordRamLimit')}
              </label>
              <input
                id="sys-ram-limit-pct"
                name="prerecord_ram_limit_pct"
                type="number"
                min="5"
                max="80"
                autoComplete="off"
                value={ramLimitPct}
                onInput={(e) => setRamLimitPct(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label
                htmlFor="sys-segment-duration"
                class="block text-xs font-medium mb-1 text-slate-500"
              >
                {t.value('segmentDurationLabel')}
              </label>
              <select
                id="sys-segment-duration"
                name="segment_duration_secs"
                value={String(segmentDurationSecs)}
                onChange={(e) => setSegmentDurationSecs(Number(e.target.value))}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              >
                <option value="60">{t.value('segmentDuration60')}</option>
                <option value="180">{t.value('segmentDuration180')}</option>
                <option value="300">{t.value('segmentDuration300')}</option>
                {![60, 180, 300].includes(Number(segmentDurationSecs)) && (
                  <option value={String(segmentDurationSecs)}>{segmentDurationSecs}s</option>
                )}
              </select>
            </div>
            <div class="sm:col-span-3">
              <label
                htmlFor="sys-trusted-proxies"
                class="block text-xs font-medium mb-1 text-slate-500"
              >
                {t.value('trustedProxiesLabel')}
              </label>
              <textarea
                id="sys-trusted-proxies"
                name="trusted_proxies"
                rows="3"
                autoComplete="off"
                value={proxiesText}
                onInput={(e) => setProxiesText(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-xs font-mono"
              />
            </div>
            {whepAvailable && (
              <>
                <div>
                  <label
                    htmlFor="sys-webrtc-ip"
                    class="block text-xs font-medium mb-1 text-slate-500"
                  >
                    {t.value('webrtcPublicIpLabel')}
                  </label>
                  <input
                    id="sys-webrtc-ip"
                    name="webrtc_public_ip"
                    type="text"
                    autoComplete="off"
                    value={webrtcPublicIp}
                    onInput={(e) => setWebrtcPublicIp(e.target.value)}
                    placeholder="192.168.1.10"
                    class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm font-mono"
                  />
                </div>
                <div class="sm:col-span-2">
                  <label
                    htmlFor="sys-webrtc-ports"
                    class="block text-xs font-medium mb-1 text-slate-500"
                  >
                    {t.value('webrtcUdpPortRangeLabel')}
                  </label>
                  <input
                    id="sys-webrtc-ports"
                    name="webrtc_udp_port_range"
                    type="text"
                    autoComplete="off"
                    value={webrtcUdpPortRange}
                    onInput={(e) => setWebrtcUdpPortRange(e.target.value)}
                    placeholder="50000-50100"
                    class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm font-mono"
                  />
                </div>
              </>
            )}
          </div>
          <button
            type="submit"
            disabled={savingSettings}
            class="h-9 px-4 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 disabled:opacity-60 cursor-pointer"
          >
            {t.value('saveSettings')}
          </button>
        </form>
      )}

      {isAdmin && upd && (
        <form
          onSubmit={handleSaveUpdateSettings}
          class="p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-4 min-w-0"
        >
          <div class="flex flex-wrap items-center justify-between gap-3">
            <div class="min-w-0">
              <div class="flex items-center gap-2 font-bold text-sm text-slate-900 dark:text-white">
                <ShieldCheck class="w-4 h-4 text-brand-500 shrink-0" />
                <span>{t.value('updateTitle')}</span>
              </div>
              <p class="text-xs text-slate-500 dark:text-slate-400">{t.value('updateSubtitle')}</p>
            </div>
            <div class="flex flex-wrap items-center gap-2">
              {(upd.state === 'awaiting_confirmation' ||
                upd.status === 'MajorAvailableManualOnly') && (
                <button
                  type="button"
                  disabled={applyingUpdate}
                  onClick={handleApplyUpdate}
                  class="h-9 inline-flex items-center gap-1.5 px-3 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-700 disabled:opacity-50 cursor-pointer"
                >
                  <ArrowUpCircle class="w-3.5 h-3.5 shrink-0" />
                  <span>
                    {applyingUpdate ? t.value('updateApplying') : t.value('updateConfirmApplyBtn')}
                  </span>
                </button>
              )}
              <button
                type="button"
                disabled={checkingUpdate}
                onClick={handleCheckUpdates}
                class="h-9 inline-flex items-center gap-1.5 px-3 rounded-xl text-xs font-semibold border border-slate-300 dark:border-slate-700 hover:bg-slate-100 dark:hover:bg-slate-800/60 disabled:opacity-50 cursor-pointer"
              >
                <RefreshCw class={`w-3.5 h-3.5 ${checkingUpdate ? 'animate-spin' : ''}`} />
                <span>
                  {checkingUpdate ? t.value('updateChecking') : t.value('updateCheckNowBtn')}
                </span>
              </button>
            </div>
          </div>

          <div class="grid grid-cols-2 lg:grid-cols-4 gap-3 text-xs">
            <div class="p-3 rounded-xl border border-slate-200 dark:border-slate-800 min-w-0 break-words">
              <div class="text-slate-500">{t.value('updateCurrentVersion')}</div>
              <div class="font-bold text-sm mt-0.5 tabular-nums">v{upd.current_version}</div>
            </div>
            <div class="p-3 rounded-xl border border-slate-200 dark:border-slate-800 min-w-0 break-words">
              <div class="text-slate-500">{t.value('updateLatestVersion')}</div>
              <div
                class={`font-bold text-sm mt-0.5 tabular-nums ${
                  upd.status === 'Rejected' ||
                  upd.status === 'RolledBack' ||
                  (!upd.latest_version && (upd.state === 'error' || upd.last_error))
                    ? 'text-rose-600 dark:text-rose-400'
                    : ''
                }`}
              >
                {upd.latest_version
                  ? `v${upd.latest_version}`
                  : upd.state === 'error' || upd.last_error
                    ? t.value('updateCheckFailedShort')
                    : !upd.last_checked_at
                      ? t.value('updateNotCheckedYet')
                      : t.value('updateUpToDate')}
              </div>
            </div>
            <div class="p-3 rounded-xl border border-slate-200 dark:border-slate-800 min-w-0 break-words">
              <div class="text-slate-500">{t.value('updateStatusLabel')}</div>
              <div
                class={`font-semibold mt-0.5 ${
                  upd.status === 'Rejected' || upd.status === 'RolledBack'
                    ? 'text-rose-600 dark:text-rose-400'
                    : ''
                }`}
              >
                {localizeUpdaterState(upd.state || upd.status, locale.value)}
              </div>
            </div>
            <div class="p-3 rounded-xl border border-slate-200 dark:border-slate-800 min-w-0 break-words">
              <div class="text-slate-500">{t.value('updateLastChecked')}</div>
              <div class="font-semibold mt-0.5 tabular-nums">
                {upd.last_checked_at ? formatDateTimeMs(upd.last_checked_at, locale.value) : '—'}
              </div>
            </div>
          </div>

          {(upd.status === 'Rejected' || upd.status === 'RolledBack') && (
            <div class="p-3.5 rounded-xl border border-rose-500/50 bg-rose-500/10 text-xs text-rose-700 dark:text-rose-300 space-y-1">
              <div class="flex items-center gap-2 font-bold">
                <ShieldAlert class="w-4 h-4 shrink-0" />
                <span>
                  {upd.status === 'Rejected'
                    ? t.value('updateRejectedBannerTitle')
                    : t.value('updateRolledBackBannerTitle')}
                </span>
              </div>
              {upd.last_error && <div class="break-words">{upd.last_error}</div>}
              <div class="opacity-80">{t.value('updateSecurityBannerHint')}</div>
            </div>
          )}

          {upd.status === 'StagedPendingGate' && (
            <div class="p-3 rounded-xl border border-amber-500/40 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-200">
              {t.value('updateDeferredHint')}
            </div>
          )}

          {upd.last_error && upd.status !== 'Rejected' && upd.status !== 'RolledBack' && (
            <div class="text-xs text-rose-600 dark:text-rose-400 font-medium break-words">
              {upd.last_error}
            </div>
          )}

          <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
            <div>
              <label htmlFor="upd-policy" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('updatePolicyLabel')}
              </label>
              <select
                id="upd-policy"
                name="update_policy"
                value={updPolicy}
                onChange={(e) => setUpdPolicy(e.target.value)}
                class="h-10 w-full px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              >
                <option value="auto_apply">{t.value('updatePolicyAutoApply')}</option>
                <option value="notify_only">{t.value('updatePolicyNotifyOnly')}</option>
                <option value="disabled">{t.value('updatePolicyDisabled')}</option>
              </select>
            </div>
            <div>
              <label
                htmlFor="upd-check-times"
                class="block text-xs font-medium mb-1 text-slate-500"
              >
                {t.value('updateScheduleTimesLabel')}
              </label>
              <input
                id="upd-check-times"
                name="update_check_times"
                type="text"
                autoComplete="off"
                placeholder="00:00, 12:00"
                value={updCheckTimesText}
                onInput={(e) => setUpdCheckTimesText(e.target.value)}
                class="h-10 w-full px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm font-mono tabular-nums"
              />
            </div>
            <div>
              <div class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('updateServerTimezoneLabel')}
              </div>
              <div class="h-10 px-3 rounded-xl border border-slate-200 dark:border-slate-800 bg-slate-50 dark:bg-[#0b110e]/70 text-xs font-mono flex items-center text-slate-700 dark:text-slate-300 truncate">
                {upd.local_timezone || 'UTC (+00:00)'}
              </div>
            </div>
          </div>

          <button
            type="submit"
            disabled={savingPolicy}
            class="h-9 px-4 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 disabled:opacity-60 cursor-pointer"
          >
            {t.value('updateSavePolicyBtn')}
          </button>
        </form>
      )}
    </div>
  );
}
