import { useEffect, useState } from 'preact/hooks';
import { BellRing, Edit3, Plus, RefreshCw, Send, Trash2 } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import {
  alertRules,
  locale,
  notificationChannels,
  pushToast,
  refreshAlertRules,
  refreshNotificationChannels,
  t,
} from '../state/appStore.js';
import {
  localizeAlertMode,
  localizeChannelType,
  localizeEventType,
} from '../utils/statusLocalizer.js';
import { LazyView } from '../components/LazyView.jsx';
import { ConfirmActionModal } from '../components/ConfirmActionModal.jsx';

const loadChannelModal = () => import('../components/ChannelModal.jsx');
const loadAlertRuleModal = () => import('../components/AlertRuleModal.jsx');

export function NotificationsPage() {
  const [activeTab, setActiveTab] = useState('channels'); // 'channels' | 'rules'
  const [cameras, setCameras] = useState([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [testingId, setTestingId] = useState(null);
  const [modalChannel, setModalChannel] = useState(null); // null | 'new' | obj
  const [modalRule, setModalRule] = useState(null); // null | 'new' | obj
  const [confirmDeleteChannel, setConfirmDeleteChannel] = useState(null);
  const [confirmDeleteRule, setConfirmDeleteRule] = useState(null);
  const [deleting, setDeleting] = useState(false);

  const loadAll = async () => {
    setLoading(true);
    setLoadError('');
    try {
      const [, , cams] = await Promise.all([
        refreshNotificationChannels({ throwOnError: true }),
        refreshAlertRules({ throwOnError: true }),
        apiRequest('/api/v1/cameras').catch(() => null),
      ]);
      if (cams) setCameras(cams?.items || cams || []);
    } catch (err) {
      setLoadError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadAll();
  }, []);

  const channels = notificationChannels.value || [];
  const rules = alertRules.value || [];

  const handleTestChannel = async (ch) => {
    setTestingId(ch.id);
    try {
      const res = await apiRequest(`/api/v1/notifications/channels/${ch.id}/test`, {
        method: 'POST',
      });
      const detail = res?.detail_key
        ? t.value(res.detail_key, res.detail_params)
        : t.value('notifTestSuccessToast');
      pushToast(`${ch.name}: ${detail} (${res?.latency_ms ?? 0} ms)`, 'info');
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setTestingId(null);
    }
  };

  const handleDeleteChannel = async (ch) => {
    setDeleting(true);
    try {
      await apiRequest(`/api/v1/notifications/channels/${ch.id}`, { method: 'DELETE' });
      setConfirmDeleteChannel(null);
      pushToast(t.value('channelDeletedToast'), 'info');
      await refreshNotificationChannels();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setDeleting(false);
    }
  };

  const handleToggleRule = async (r) => {
    try {
      await apiRequest(`/api/v1/notifications/rules/${r.id}`, {
        method: 'PUT',
        body: { enabled: !r.enabled },
      });
      await refreshAlertRules();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleDeleteRule = async (r) => {
    setDeleting(true);
    try {
      await apiRequest(`/api/v1/notifications/rules/${r.id}`, { method: 'DELETE' });
      setConfirmDeleteRule(null);
      pushToast(t.value('ruleDeletedToast'), 'info');
      await refreshAlertRules();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setDeleting(false);
    }
  };

  return (
    <div class="space-y-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white flex items-center gap-2">
            <BellRing class="w-5 h-5 text-emerald-500 shrink-0" />
            <span>{t.value('notificationsPageTitle')}</span>
          </h1>
          <p class="text-xs text-slate-500 dark:text-slate-400">
            {t.value('notificationsPageSubtitle')}
          </p>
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
          <button
            type="button"
            onClick={() =>
              activeTab === 'channels' ? setModalChannel('new') : setModalRule('new')
            }
            class="h-9 inline-flex items-center gap-1.5 px-3.5 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 cursor-pointer"
          >
            <Plus class="w-4 h-4" />
            <span>
              {activeTab === 'channels' ? t.value('addChannelBtn') : t.value('addRuleBtn')}
            </span>
          </button>
        </div>
      </div>

      {/* Tabs */}
      <div class="max-w-full inline-flex flex-wrap rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] p-1 gap-1">
        <button
          type="button"
          onClick={() => setActiveTab('channels')}
          class={`h-8 px-3.5 rounded-lg text-xs font-semibold transition cursor-pointer ${
            activeTab === 'channels'
              ? 'bg-emerald-600 text-white'
              : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/5'
          }`}
        >
          {t.value('tabChannels')} ({channels.length})
        </button>
        <button
          type="button"
          onClick={() => setActiveTab('rules')}
          class={`h-8 px-3.5 rounded-lg text-xs font-semibold transition cursor-pointer ${
            activeTab === 'rules'
              ? 'bg-emerald-600 text-white'
              : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/5'
          }`}
        >
          {t.value('tabAlertRules')} ({rules.length})
        </button>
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

      {loading && channels.length === 0 && rules.length === 0 ? (
        <div class="p-8 text-center text-sm text-slate-500">{t.value('loadingLabel')}</div>
      ) : activeTab === 'channels' ? (
        channels.length === 0 ? (
          <div class="p-8 rounded-2xl border border-dashed border-slate-300 dark:border-emerald-950/60 text-center space-y-3">
            <div class="text-sm text-slate-500 dark:text-slate-400">{t.value('noChannelsYet')}</div>
            <button
              type="button"
              onClick={() => setModalChannel('new')}
              class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 cursor-pointer"
            >
              <Plus class="w-4 h-4" />
              <span>{t.value('addChannelBtn')}</span>
            </button>
          </div>
        ) : (
          <div class="grid grid-cols-1 lg:grid-cols-2 gap-4">
            {channels.map((ch) => (
              <div
                key={ch.id}
                class="p-4 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-3 min-w-0"
              >
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="min-w-0">
                    <div class="font-bold text-sm text-slate-900 dark:text-white truncate">
                      {ch.name}
                    </div>
                    <div class="text-xs text-slate-500 dark:text-slate-400 mt-0.5 flex flex-wrap gap-2">
                      <span class="px-2 py-0.5 rounded-md bg-slate-100 dark:bg-white/10 font-semibold text-[10px]">
                        {localizeChannelType(ch.channel_type, locale.value)}
                      </span>
                      <span>{t.value('notifCooldownLabel', { seconds: ch.cooldown_secs })}</span>
                      {ch.attach_snapshot && <span>• JPEG</span>}
                      {ch.attach_clip && <span>• MP4</span>}
                    </div>
                  </div>
                  <span
                    class={`px-2 py-0.5 rounded-full text-[11px] font-semibold ${
                      ch.enabled
                        ? 'bg-emerald-500/15 text-emerald-700 dark:text-emerald-300'
                        : 'bg-slate-500/15 text-slate-500'
                    }`}
                  >
                    {ch.enabled ? t.value('statusActiveLabel') : t.value('statusDisabledLabel')}
                  </span>
                </div>

                <div class="flex flex-wrap items-center justify-end gap-2 pt-2.5 border-t border-slate-100 dark:border-emerald-950/50">
                  <button
                    type="button"
                    disabled={testingId === ch.id}
                    onClick={() => handleTestChannel(ch)}
                    class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-semibold border border-emerald-500/40 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 cursor-pointer"
                  >
                    <Send class="w-3.5 h-3.5" />
                    <span>
                      {testingId === ch.id ? t.value('channelTesting') : t.value('channelTestBtn')}
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setModalChannel(ch)}
                    class="h-8 inline-flex items-center gap-1 px-3 rounded-lg text-xs font-medium border border-slate-200 dark:border-slate-800 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                  >
                    <Edit3 class="w-3.5 h-3.5" />
                    <span>{t.value('editBtn')}</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setConfirmDeleteChannel(ch)}
                    class="h-8 inline-flex items-center gap-1 px-3 rounded-lg text-xs font-medium text-rose-600 dark:text-rose-400 hover:bg-rose-500/10 cursor-pointer"
                  >
                    <Trash2 class="w-3.5 h-3.5" />
                    <span>{t.value('deleteBtn')}</span>
                  </button>
                </div>
              </div>
            ))}
          </div>
        )
      ) : rules.length === 0 ? (
        <div class="p-8 rounded-2xl border border-dashed border-slate-300 dark:border-emerald-950/60 text-center space-y-3">
          <div class="text-sm text-slate-500 dark:text-slate-400">{t.value('noRulesYet')}</div>
          <button
            type="button"
            onClick={() => setModalRule('new')}
            class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 cursor-pointer"
          >
            <Plus class="w-4 h-4" />
            <span>{t.value('addRuleBtn')}</span>
          </button>
        </div>
      ) : (
        <div class="space-y-3">
          {rules.map((r) => (
            <div
              key={r.id}
              class="p-4 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-2.5"
            >
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="min-w-0">
                  <div class="font-bold text-sm text-slate-900 dark:text-white">{r.name}</div>
                  <div class="text-xs text-slate-500 dark:text-slate-400 mt-1 flex flex-wrap gap-1.5">
                    {r.active_modes.map((m) => (
                      <span
                        key={m}
                        class="px-2 py-0.5 rounded bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[10px] font-bold"
                      >
                        {localizeAlertMode(m, locale.value)}
                      </span>
                    ))}
                    {r.trigger_types.map((tr) => (
                      <span
                        key={tr}
                        class="px-2 py-0.5 rounded bg-sky-500/15 text-sky-700 dark:text-sky-300 text-[10px] font-semibold"
                      >
                        {localizeEventType(tr, locale.value)}
                      </span>
                    ))}
                    {r.target_labels.length > 0 && (
                      <span class="px-2 py-0.5 rounded bg-violet-500/15 text-violet-700 dark:text-violet-300 text-[10px] font-semibold">
                        {r.target_labels.join(', ')} ({'>='} {Math.round(r.min_confidence * 100)}%)
                      </span>
                    )}
                    {r.sync_offsite && (
                      <span class="px-2 py-0.5 rounded bg-amber-500/15 text-amber-700 dark:text-amber-300 text-[10px] font-semibold">
                        {t.value('ruleSyncOffsiteBadge')}
                      </span>
                    )}
                  </div>
                </div>

                <label htmlFor={`rule-enabled-${r.id}`} class="inline-flex items-center gap-1.5 text-xs cursor-pointer">
                  <input
                    id={`rule-enabled-${r.id}`}
                    name={`rule_enabled_${r.id}`}
                    type="checkbox"
                    checked={r.enabled}
                    onChange={() => handleToggleRule(r)}
                    class="accent-emerald-600"
                  />
                  <span>{t.value('pluginEnabledLabel')}</span>
                </label>
              </div>

              <div class="flex flex-wrap items-center justify-end gap-2 pt-2.5 border-t border-slate-100 dark:border-emerald-950/50">
                <button
                  type="button"
                  onClick={() => setModalRule(r)}
                  class="h-8 inline-flex items-center gap-1 px-3 rounded-lg text-xs font-medium border border-slate-200 dark:border-slate-800 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                >
                  <Edit3 class="w-3.5 h-3.5" />
                  <span>{t.value('editBtn')}</span>
                </button>
                <button
                  type="button"
                  onClick={() => setConfirmDeleteRule(r)}
                  class="h-8 inline-flex items-center gap-1 px-3 rounded-lg text-xs font-medium text-rose-600 dark:text-rose-400 hover:bg-rose-500/10 cursor-pointer"
                >
                  <Trash2 class="w-3.5 h-3.5" />
                  <span>{t.value('deleteBtn')}</span>
                </button>
              </div>
            </div>
          ))}
        </div>
      )}

      {modalChannel && (
        <LazyView
          loader={loadChannelModal}
          exportName="ChannelModal"
          fallback={null}
          componentProps={{
            channel: modalChannel === 'new' ? null : modalChannel,
            onClose: () => setModalChannel(null),
            onSaved: async () => {
              setModalChannel(null);
              await refreshNotificationChannels();
            },
          }}
        />
      )}

      {modalRule && (
        <LazyView
          loader={loadAlertRuleModal}
          exportName="AlertRuleModal"
          fallback={null}
          componentProps={{
            rule: modalRule === 'new' ? null : modalRule,
            cameras,
            channels,
            onClose: () => setModalRule(null),
            onSaved: async () => {
              setModalRule(null);
              await refreshAlertRules();
            },
          }}
        />
      )}

      <ConfirmActionModal
        open={Boolean(confirmDeleteChannel)}
        title={t.value('confirmDeleteChannelTitle')}
        message={t.value('confirmDeleteChannelMsg')}
        itemLabel={confirmDeleteChannel?.name || ''}
        confirmLabel={t.value('deleteBtn')}
        cancelLabel={t.value('cancel')}
        tone="danger"
        busy={deleting}
        onCancel={() => setConfirmDeleteChannel(null)}
        onConfirm={() => confirmDeleteChannel && handleDeleteChannel(confirmDeleteChannel)}
      />

      <ConfirmActionModal
        open={Boolean(confirmDeleteRule)}
        title={t.value('confirmDeleteRuleTitle')}
        message={t.value('confirmDeleteRuleMsg')}
        itemLabel={confirmDeleteRule?.name || ''}
        confirmLabel={t.value('deleteBtn')}
        cancelLabel={t.value('cancel')}
        tone="danger"
        busy={deleting}
        onCancel={() => setConfirmDeleteRule(null)}
        onConfirm={() => confirmDeleteRule && handleDeleteRule(confirmDeleteRule)}
      />
    </div>
  );
}
