import { useEffect, useState } from 'preact/hooks';
import { Save, X } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { locale, pushToast, t } from '../state/appStore.js';
import {
  localizeAlertMode,
  localizeChannelType,
  localizeEventType,
} from '../utils/statusLocalizer.js';

const ALL_MODES = ['home', 'away', 'night'];
const ALL_TRIGGERS = [
  'ai_object',
  'motion',
  'tamper',
  'line_crossing',
  'onvif',
  'ac_power_lost',
  'battery_critical',
  'storage_floor',
  'smart_warning',
];

export function AlertRuleModal({ rule, cameras, channels, onSaved, onClose }) {
  const isEdit = Boolean(rule);
  const [name, setName] = useState(rule?.name || '');
  const [cameraId, setCameraId] = useState(rule?.camera_id ? String(rule.camera_id) : '');
  const [zoneId, setZoneId] = useState(rule?.zone_id ? String(rule.zone_id) : '');
  const [zones, setZones] = useState([]);
  const [activeModes, setActiveModes] = useState(rule?.active_modes || ['away', 'night']);
  const [triggerTypes, setTriggerTypes] = useState(
    rule?.trigger_types || ['ai_object', 'motion', 'onvif'],
  );
  const [targetLabels, setTargetLabels] = useState(
    Array.isArray(rule?.target_labels) ? rule.target_labels.join(', ') : '',
  );
  const [minConfidence, setMinConfidence] = useState(String(rule?.min_confidence ?? 0.5));
  const [channelIds, setChannelIds] = useState(rule?.channel_ids || []);
  const [syncOffsite, setSyncOffsite] = useState(Boolean(rule?.sync_offsite));
  const [enabled, setEnabled] = useState(rule?.enabled ?? true);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === 'Escape' && !saving) onClose?.();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [saving, onClose]);

  useEffect(() => {
    if (!cameraId) {
      setZones([]);
      setZoneId('');
      return;
    }
    apiRequest(`/api/v1/cameras/${cameraId}/zones`)
      .then((res) => {
        const list = (res?.items || res || []).filter((z) => z.zone_type === 'detection');
        setZones(list);
      })
      .catch(() => setZones([]));
  }, [cameraId]);

  const toggleItem = (list, setter, item) => {
    setter(list.includes(item) ? list.filter((x) => x !== item) : [...list, item]);
  };

  const handleSubmit = async (e) => {
    e.preventDefault();
    if (activeModes.length === 0 || triggerTypes.length === 0) {
      pushToast(t.value('ruleSelectModeAndTriggerError'), 'error');
      return;
    }
    setSaving(true);
    try {
      const payload = {
        name: name.trim(),
        camera_id: cameraId ? Number(cameraId) : null,
        zone_id: zoneId ? Number(zoneId) : null,
        active_modes: activeModes,
        trigger_types: triggerTypes,
        target_labels: targetLabels
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean),
        min_confidence: Math.min(1, Math.max(0, Number(minConfidence || 0.5))),
        channel_ids: channelIds,
        sync_offsite: Boolean(syncOffsite),
        enabled: Boolean(enabled),
      };

      if (isEdit) {
        await apiRequest(`/api/v1/notifications/rules/${rule.id}`, {
          method: 'PUT',
          body: payload,
        });
      } else {
        await apiRequest('/api/v1/notifications/rules', {
          method: 'POST',
          body: payload,
        });
      }
      pushToast(t.value('savedSuccessToast'), 'info');
      onSaved();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
      onClick={() => {
        if (!saving) onClose?.();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="alert-rule-modal-title"
        onClick={(e) => e.stopPropagation()}
        class="w-full max-w-lg max-h-[90dvh] overflow-y-auto rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] p-5 shadow-xl space-y-4"
      >
        <div class="flex items-center justify-between gap-2">
          <h3 id="alert-rule-modal-title" class="text-base font-bold text-slate-900 dark:text-white">
            {isEdit ? t.value('editRuleTitle') : t.value('addRuleBtn')}
          </h3>
          <button
            type="button"
            onClick={onClose}
            aria-label={t.value('close')}
            class="p-1.5 rounded-lg text-slate-500 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
          >
            <X class="w-4 h-4" />
          </button>
        </div>

        <form onSubmit={handleSubmit} class="space-y-3 text-xs">
          <label htmlFor="rule-name" class="block space-y-1">
            <span class="font-medium text-slate-700 dark:text-slate-300">
              {t.value('ruleNameLabel')}
            </span>
            <input
              id="rule-name"
              name="name"
              required
              value={name}
              onInput={(e) => setName(e.target.value)}
              placeholder={t.value('ruleNamePlaceholder')}
              class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white"
            />
          </label>

          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label htmlFor="rule-camera" class="block space-y-1">
              <span class="font-medium text-slate-700 dark:text-slate-300">
                {t.value('ruleCameraLabel')}
              </span>
              <select
                id="rule-camera"
                name="camera_id"
                value={cameraId}
                onChange={(e) => setCameraId(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white"
              >
                <option value="">{t.value('allCameras')}</option>
                {(cameras || []).map((c) => (
                  <option key={c.id} value={String(c.id)}>
                    {c.name}
                  </option>
                ))}
              </select>
            </label>

            <label htmlFor="rule-zone" class="block space-y-1">
              <span class="font-medium text-slate-700 dark:text-slate-300">
                {t.value('ruleZoneLabel')}
              </span>
              <select
                id="rule-zone"
                name="zone_id"
                value={zoneId}
                disabled={!cameraId}
                onChange={(e) => setZoneId(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white disabled:opacity-50"
              >
                <option value="">{t.value('ruleAllZones')}</option>
                {zones.map((z) => (
                  <option key={z.id} value={String(z.id)}>
                    {z.name}
                  </option>
                ))}
              </select>
            </label>
          </div>

          <div class="space-y-1.5">
            <span class="block font-medium text-slate-700 dark:text-slate-300">
              {t.value('ruleActiveModesLabel')}
            </span>
            <div class="flex flex-wrap gap-2">
              {ALL_MODES.map((m) => {
                const active = activeModes.includes(m);
                return (
                  <button
                    key={m}
                    type="button"
                    onClick={() => toggleItem(activeModes, setActiveModes, m)}
                    class={`px-3 py-1.5 rounded-lg font-semibold border cursor-pointer ${
                      active
                        ? 'bg-emerald-600 text-white border-emerald-600'
                        : 'border-slate-200 dark:border-slate-800 text-slate-600 dark:text-slate-300'
                    }`}
                  >
                    {localizeAlertMode(m, locale.value)}
                  </button>
                );
              })}
            </div>
          </div>

          <div class="space-y-1.5">
            <span class="block font-medium text-slate-700 dark:text-slate-300">
              {t.value('ruleTriggerTypesLabel')}
            </span>
            <div class="flex flex-wrap gap-1.5">
              {ALL_TRIGGERS.map((tr) => {
                const active = triggerTypes.includes(tr);
                return (
                  <button
                    key={tr}
                    type="button"
                    onClick={() => toggleItem(triggerTypes, setTriggerTypes, tr)}
                    class={`px-2.5 py-1 rounded-lg font-medium border cursor-pointer ${
                      active
                        ? 'bg-sky-600 text-white border-sky-600'
                        : 'border-slate-200 dark:border-slate-800 text-slate-600 dark:text-slate-300'
                    }`}
                  >
                    {localizeEventType(tr, locale.value)}
                  </button>
                );
              })}
            </div>
          </div>

          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label htmlFor="rule-target-labels" class="block space-y-1">
              <span class="font-medium text-slate-700 dark:text-slate-300">
                {t.value('ruleTargetLabelsLabel')}
              </span>
              <input
                id="rule-target-labels"
                name="target_labels"
                value={targetLabels}
                onInput={(e) => setTargetLabels(e.target.value)}
                placeholder={t.value('aiLabelsExamplePlaceholder')}
                class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white"
              />
            </label>
            <label htmlFor="rule-min-confidence" class="block space-y-1">
              <span class="font-medium text-slate-700 dark:text-slate-300">
                {t.value('ruleMinConfidenceLabel')} ({minConfidence})
              </span>
              <input
                id="rule-min-confidence"
                name="min_confidence"
                type="number"
                step="0.05"
                min="0"
                max="1"
                value={minConfidence}
                onInput={(e) => setMinConfidence(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white"
              />
            </label>
          </div>

          <div class="space-y-1.5">
            <span class="block font-medium text-slate-700 dark:text-slate-300">
              {t.value('ruleChannelsLabel')}
            </span>
            {(channels || []).length === 0 ? (
              <div class="text-slate-400 italic">{t.value('noChannelsYet')}</div>
            ) : (
              <div class="flex flex-wrap gap-2">
                {channels.map((ch) => (
                  <label
                    key={ch.id}
                    htmlFor={`rule-ch-${ch.id}`}
                    class="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-emerald-950/60 cursor-pointer"
                  >
                    <input
                      id={`rule-ch-${ch.id}`}
                      name={`rule_channel_${ch.id}`}
                      type="checkbox"
                      checked={channelIds.includes(ch.id)}
                      onChange={() => toggleItem(channelIds, setChannelIds, ch.id)}
                      class="accent-emerald-600"
                    />
                    <span class="text-slate-700 dark:text-slate-200">
                      {ch.name} ({localizeChannelType(ch.channel_type, locale.value)})
                    </span>
                  </label>
                ))}
              </div>
            )}
          </div>

          <div class="space-y-2 pt-1">
            <label htmlFor="rule-sync-offsite" class="flex items-center gap-2 text-slate-700 dark:text-slate-300 cursor-pointer">
              <input
                id="rule-sync-offsite"
                name="sync_offsite"
                type="checkbox"
                checked={syncOffsite}
                onChange={(e) => setSyncOffsite(e.currentTarget.checked)}
                class="accent-emerald-600"
              />
              <span>{t.value('ruleSyncOffsiteLabel')}</span>
            </label>
            <label htmlFor="rule-enabled" class="flex items-center gap-2 text-slate-700 dark:text-slate-300 cursor-pointer">
              <input
                id="rule-enabled"
                name="enabled"
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabled(e.currentTarget.checked)}
                class="accent-emerald-600"
              />
              <span>{t.value('pluginEnabledLabel')}</span>
            </label>
          </div>

          <div class="flex flex-wrap justify-end gap-2 pt-2 border-t border-slate-200 dark:border-emerald-950/60">
            <button
              type="button"
              onClick={onClose}
              class="h-9 px-3.5 rounded-xl border border-slate-200 dark:border-slate-800 text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
            >
              {t.value('cancel')}
            </button>
            <button
              type="submit"
              disabled={saving}
              class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl font-semibold bg-emerald-600 text-white hover:bg-emerald-500 disabled:opacity-50 cursor-pointer"
            >
              <Save class="w-3.5 h-3.5" />
              <span>{t.value('save')}</span>
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
