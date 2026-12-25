import { HelpHint } from '../components/HelpHint.jsx';
import { useEffect, useState } from 'preact/hooks';
import {
  Activity,
  Cloud,
  Cpu,
  Edit3,
  Plus,
  RefreshCw,
  Trash2,
} from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { pluginsList, pushToast, refreshPlugins, t } from '../state/appStore.js';
import { LazyView } from '../components/LazyView.jsx';
import { ConfirmActionModal } from '../components/ConfirmActionModal.jsx';

const loadPluginModal = () => import('../components/PluginModal.jsx');

const STATUS_BADGE = {
  online: 'bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30',
  circuit_open: 'bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30',
  error: 'bg-rose-500/15 text-rose-700 dark:text-rose-300 border-rose-500/30',
  idle: 'bg-slate-500/15 text-slate-600 dark:text-slate-300 border-slate-500/30',
};

const PLUGIN_TYPE_KEY = {
  codeproject_ai: 'presetCodeProjectAi',
  vision_api: 'presetVisionApi',
  local_ai_sidecar: 'presetLocalSidecar',
  s3_offsite: 'presetS3Offsite',
  mqtt: 'pluginTypeMqtt',
  go2rtc_sidecar: 'pluginTypeGo2Rtc',
};

export function PluginsPage() {
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [modalPlugin, setModalPlugin] = useState(null); // null | 'new' | obj
  const [testingId, setTestingId] = useState(null);
  const [confirmDeletePlugin, setConfirmDeletePlugin] = useState(null);
  const [deletingPlugin, setDeletingPlugin] = useState(false);

  const loadPlugins = async () => {
    setLoading(true);
    setLoadError('');
    try {
      await refreshPlugins({ throwOnError: true });
    } catch (err) {
      setLoadError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadPlugins();
  }, []);

  const handleTest = async (plugin) => {
    setTestingId(plugin.id);
    try {
      const res = await apiRequest(`/api/v1/plugins/${plugin.id}/test`, { method: 'POST' });
      if (res?.healthy) {
        pushToast(
          t.value('pluginTestOkToast', { name: plugin.name, ms: res.latency_ms ?? 0 }),
          'info',
        );
      } else {
        pushToast(
          t.value('pluginTestErrorToast', {
            name: plugin.name,
            detail: res?.detail || t.value('statusError'),
          }),
          'error',
        );
      }
      await refreshPlugins();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setTestingId(null);
    }
  };

  const handleToggleEnabled = async (plugin) => {
    try {
      await apiRequest(`/api/v1/plugins/${plugin.id}`, {
        method: 'PUT',
        body: { enabled: !plugin.enabled },
      });
      await refreshPlugins();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleDelete = async (plugin) => {
    setDeletingPlugin(true);
    try {
      await apiRequest(`/api/v1/plugins/${plugin.id}`, { method: 'DELETE' });
      setConfirmDeletePlugin(null);
      pushToast(t.value('pluginDeletedToast'), 'info');
      await refreshPlugins();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setDeletingPlugin(false);
    }
  };

  const items = pluginsList.value || [];

  const statusText = (st) => {
    if (st === 'online') return t.value('pluginStatusOnline');
    if (st === 'circuit_open') return t.value('pluginStatusCircuitOpen');
    if (st === 'error') return t.value('pluginStatusError');
    return t.value('pluginStatusIdle');
  };

  return (
    <div class="space-y-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white flex items-center gap-2">
            <Cpu class="w-5 h-5 text-emerald-500 shrink-0" />
            <span>{t.value('pluginsPageTitle')}</span> <HelpHint titleKey="helpPluginsTitle" bodyKey="helpPluginsBody" />
          </h1>
          <p class="text-xs text-slate-500 dark:text-slate-400">
            {t.value('pluginsPageSubtitle')}
          </p>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={loadPlugins}
            class="h-9 inline-flex items-center gap-1.5 px-3 rounded-xl text-xs font-medium border border-slate-200 dark:border-slate-800 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
          >
            <RefreshCw class="w-3.5 h-3.5" />
            <span>{t.value('refresh')}</span>
          </button>
          <button
            type="button"
            onClick={() => setModalPlugin('new')}
            class="h-9 inline-flex items-center gap-1.5 px-3.5 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 cursor-pointer"
          >
            <Plus class="w-4 h-4" />
            <span>{t.value('addPluginBtn')}</span>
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
            onClick={loadPlugins}
            class="h-8 px-3 rounded-lg bg-rose-600 text-white font-semibold hover:bg-rose-700 cursor-pointer"
          >
            {t.value('retryBtn')}
          </button>
        </div>
      )}

      {loading && items.length === 0 ? (
        <div class="p-8 text-center text-sm text-slate-500">{t.value('loadingLabel')}</div>
      ) : items.length === 0 ? (
        <div class="p-8 rounded-2xl border border-dashed border-slate-300 dark:border-emerald-950/60 text-center space-y-3">
          <div class="text-sm text-slate-500 dark:text-slate-400">{t.value('noPluginsYet')}</div>
          <button
            type="button"
            onClick={() => setModalPlugin('new')}
            class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 cursor-pointer"
          >
            <Plus class="w-4 h-4" />
            <span>{t.value('addPluginBtn')}</span>
          </button>
        </div>
      ) : (
        <div class="grid grid-cols-1 lg:grid-cols-2 gap-4">
          {items.map((p) => {
            const isS3 = p.plugin_type === 's3_offsite';
            return (
              <div
                key={p.id}
                class="p-4 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-3 min-w-0"
              >
                <div class="flex flex-wrap items-start justify-between gap-2">
                  <div class="min-w-0 flex-1">
                    <div class="flex flex-wrap items-center gap-2">
                      {isS3 ? (
                        <Cloud class="w-4 h-4 text-sky-500 shrink-0" />
                      ) : (
                        <Cpu class="w-4 h-4 text-emerald-500 shrink-0" />
                      )}
                      <span class="font-bold text-sm text-slate-900 dark:text-white truncate">
                        {p.name}
                      </span>
                      <span class="px-2 py-0.5 rounded-md text-[10px] font-semibold bg-slate-100 dark:bg-white/10 text-slate-700 dark:text-slate-300">
                        {PLUGIN_TYPE_KEY[p.plugin_type]
                          ? t.value(PLUGIN_TYPE_KEY[p.plugin_type])
                          : p.plugin_type}
                      </span>
                      {p.plugin_type === 'mqtt' && p.last_status === 'online' && (
                        <span class="px-2 py-0.5 rounded-md text-[10px] font-semibold bg-sky-500/15 text-sky-700 dark:text-sky-300 border border-sky-500/30">
                          {t.value('mqttHaBadge')}
                        </span>
                      )}
                    </div>
                    <div class="text-xs font-mono text-slate-500 dark:text-slate-400 break-all mt-1">
                      {p.endpoint_url}
                    </div>
                  </div>

                  <span
                    class={`px-2 py-0.5 rounded-full text-[11px] font-semibold border shrink-0 ${
                      STATUS_BADGE[p.last_status] || STATUS_BADGE.idle
                    }`}
                  >
                    {statusText(p.last_status)}
                  </span>
                </div>

                <div class="flex flex-wrap items-center gap-3 text-[11px] text-slate-600 dark:text-slate-400">
                  {isS3 ? (
                    <>
                      <span>Bucket: {p.config?.bucket || '-'}</span>
                      <span>Region: {p.config?.region || 'auto'}</span>
                    </>
                  ) : (
                    <>
                      <span>{t.value('pluginMaxFpsShort', { fps: p.max_fps })}</span>
                      <span>{t.value('pluginTimeoutShort', { ms: p.timeout_ms })}</span>
                    </>
                  )}
                  <label htmlFor={`plugin-enabled-${p.id}`} class="inline-flex items-center gap-1.5 ml-auto cursor-pointer">
                    <input
                      id={`plugin-enabled-${p.id}`}
                      name={`plugin_enabled_${p.id}`}
                      type="checkbox"
                      checked={p.enabled}
                      onChange={() => handleToggleEnabled(p)}
                      class="accent-emerald-600"
                    />
                    <span>{t.value('pluginEnabledLabel')}</span>
                  </label>
                </div>

                {p.last_error && (
                  <div class="p-2 rounded-xl bg-rose-500/10 border border-rose-500/20 text-[11px] text-rose-600 dark:text-rose-300 break-words">
                    {p.last_error}
                  </div>
                )}

                <div class="flex flex-wrap items-center justify-end gap-2 pt-2.5 border-t border-slate-100 dark:border-emerald-950/50">
                  <button
                    type="button"
                    disabled={testingId === p.id}
                    onClick={() => handleTest(p)}
                    class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-semibold border border-emerald-500/40 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 cursor-pointer"
                  >
                    <Activity class="w-3.5 h-3.5" />
                    <span>
                      {testingId === p.id ? t.value('pluginTesting') : t.value('pluginTestBtn')}
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setModalPlugin(p)}
                    class="h-8 inline-flex items-center gap-1 px-3 rounded-lg text-xs font-medium border border-slate-200 dark:border-slate-800 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                  >
                    <Edit3 class="w-3.5 h-3.5" />
                    <span>{t.value('editBtn')}</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setConfirmDeletePlugin(p)}
                    class="h-8 inline-flex items-center gap-1 px-3 rounded-lg text-xs font-medium text-rose-600 dark:text-rose-400 hover:bg-rose-500/10 cursor-pointer"
                  >
                    <Trash2 class="w-3.5 h-3.5" />
                    <span>{t.value('deleteBtn')}</span>
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {modalPlugin && (
        <LazyView
          loader={loadPluginModal}
          exportName="PluginModal"
          fallback={null}
          componentProps={{
            plugin: modalPlugin === 'new' ? null : modalPlugin,
            onClose: () => setModalPlugin(null),
            onSaved: async () => {
              setModalPlugin(null);
              await refreshPlugins();
            },
          }}
        />
      )}

      <ConfirmActionModal
        open={Boolean(confirmDeletePlugin)}
        title={t.value('confirmDeletePluginTitle')}
        message={t.value('confirmDeletePluginMsg')}
        itemLabel={confirmDeletePlugin?.name || ''}
        confirmLabel={t.value('deleteBtn')}
        cancelLabel={t.value('cancel')}
        tone="danger"
        busy={deletingPlugin}
        onCancel={() => setConfirmDeletePlugin(null)}
        onConfirm={() => confirmDeletePlugin && handleDelete(confirmDeletePlugin)}
      />
    </div>
  );
}
