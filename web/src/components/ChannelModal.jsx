import { useEffect, useState } from 'preact/hooks';
import { Save, X } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { locale, pushToast, t } from '../state/appStore.js';
import { localizeChannelType } from '../utils/statusLocalizer.js';

const SECRET_MASK = '••••••••';

export function ChannelModal({ channel, onSaved, onClose }) {
  const isEdit = Boolean(channel);
  const cfg = channel?.config || {};

  const [name, setName] = useState(channel?.name || '');
  const [channelType, setChannelType] = useState(channel?.channel_type || 'telegram');
  const [cooldownSecs, setCooldownSecs] = useState(String(channel?.cooldown_secs ?? 30));
  const [attachSnapshot, setAttachSnapshot] = useState(channel?.attach_snapshot ?? true);
  const [attachClip, setAttachClip] = useState(channel?.attach_clip ?? false);
  const [enabled, setEnabled] = useState(channel?.enabled ?? true);

  // Telegram
  const [botToken, setBotToken] = useState(cfg.bot_token ? SECRET_MASK : '');
  const [chatId, setChatId] = useState(cfg.chat_id || '');
  const [threadId, setThreadId] = useState(cfg.message_thread_id ? String(cfg.message_thread_id) : '');
  const [apiBaseUrl, setApiBaseUrl] = useState(cfg.api_base_url || 'https://api.telegram.org');

  // Zalo & Webhook / Discord
  const [webhookUrl, setWebhookUrl] = useState(cfg.webhook_url || cfg.url || '');
  const [accessToken, setAccessToken] = useState(cfg.access_token ? SECRET_MASK : '');
  const [recipientId, setRecipientId] = useState(cfg.recipient_id || '');
  const [zaloApiUrl, setZaloApiUrl] = useState(cfg.api_url || 'https://openapi.zalo.me/v3.0/oa/message/cs');
  const [bridgeUrl, setBridgeUrl] = useState(cfg.bridge_url || '');
  const [bridgeToken, setBridgeToken] = useState(cfg.bridge_token ? SECRET_MASK : '');
  const [hmacSecret, setHmacSecret] = useState(cfg.secret ? SECRET_MASK : '');

  const [saving, setSaving] = useState(false);

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === 'Escape' && !saving) onClose?.();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [saving, onClose]);

  const handleSubmit = async (e) => {
    e.preventDefault();
    setSaving(true);
    try {
      let config = {};
      if (channelType === 'telegram') {
        config = {
          bot_token: botToken.trim(),
          chat_id: chatId.trim(),
          api_base_url: apiBaseUrl.trim() || 'https://api.telegram.org',
        };
        if (threadId.trim()) {
          config.message_thread_id = Number(threadId.trim());
        }
      } else if (channelType === 'zalo_bot') {
        config = {
          webhook_url: webhookUrl.trim(),
          chat_id: chatId.trim(),
        };
      } else if (channelType === 'zalo_oa') {
        config = {
          access_token: accessToken.trim(),
          recipient_id: recipientId.trim(),
          api_url: zaloApiUrl.trim(),
        };
      } else if (channelType === 'zalo_bridge') {
        config = {
          bridge_url: bridgeUrl.trim(),
          recipient_id: recipientId.trim(),
          bridge_token: bridgeToken.trim(),
        };
      } else if (channelType === 'discord') {
        config = { webhook_url: webhookUrl.trim() };
      } else {
        config = {
          url: webhookUrl.trim(),
          secret: hmacSecret.trim(),
        };
      }

      const payload = {
        name: name.trim(),
        channel_type: channelType,
        cooldown_secs: Math.min(3600, Math.max(0, Number(cooldownSecs || 30))),
        attach_snapshot: Boolean(attachSnapshot),
        attach_clip: Boolean(attachClip),
        enabled: Boolean(enabled),
        config,
      };

      if (isEdit) {
        await apiRequest(`/api/v1/notifications/channels/${channel.id}`, {
          method: 'PUT',
          body: payload,
        });
      } else {
        await apiRequest('/api/v1/notifications/channels', {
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
        aria-labelledby="channel-modal-title"
        onClick={(e) => e.stopPropagation()}
        class="w-full max-w-lg max-h-[90dvh] overflow-y-auto rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] p-5 shadow-xl space-y-4"
      >
        <div class="flex items-center justify-between gap-2">
          <h3 id="channel-modal-title" class="text-base font-bold text-slate-900 dark:text-white">
            {isEdit ? t.value('editChannelTitle') : t.value('addChannelBtn')}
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
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label htmlFor="ch-name" class="block space-y-1">
              <span class="font-medium text-slate-700 dark:text-slate-300">
                {t.value('channelNameLabel')}
              </span>
              <input
                id="ch-name"
                name="name"
                required
                value={name}
                onInput={(e) => setName(e.target.value)}
                placeholder={t.value('channelNamePlaceholder')}
                class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white"
              />
            </label>

            <label htmlFor="ch-type" class="block space-y-1">
              <span class="font-medium text-slate-700 dark:text-slate-300">
                {t.value('channelTypeLabel')}
              </span>
              <select
                id="ch-type"
                name="channel_type"
                value={channelType}
                onChange={(e) => setChannelType(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white"
              >
                <option value="telegram">{localizeChannelType('telegram', locale.value)}</option>
                <option value="zalo_bot">{localizeChannelType('zalo_bot', locale.value)}</option>
                <option value="zalo_oa">{localizeChannelType('zalo_oa', locale.value)}</option>
                <option value="zalo_bridge">{localizeChannelType('zalo_bridge', locale.value)}</option>
                <option value="discord">{localizeChannelType('discord', locale.value)}</option>
                <option value="webhook">{localizeChannelType('webhook', locale.value)}</option>
              </select>
            </label>
          </div>

          {channelType === 'telegram' && (
            <div class="space-y-2.5 p-3 rounded-xl bg-slate-50 dark:bg-black/25 border border-slate-200 dark:border-emerald-950/50">
              <label htmlFor="ch-tg-token" class="block space-y-1">
                <span class="font-medium text-slate-700 dark:text-slate-300">
                  {t.value('telegramBotTokenLabel')}
                </span>
                <input
                  id="ch-tg-token"
                  name="bot_token"
                  autoComplete="new-password"
                  type="password"
                  required={!isEdit}
                  value={botToken}
                  onInput={(e) => setBotToken(e.target.value)}
                  class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                />
              </label>
              <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
                <label htmlFor="ch-tg-chat-id" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('telegramChatIdLabel')}
                  </span>
                  <input
                    id="ch-tg-chat-id"
                    name="chat_id"
                    required
                    value={chatId}
                    onInput={(e) => setChatId(e.target.value)}
                    placeholder="-100123456789"
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>
                <label htmlFor="ch-tg-thread-id" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('telegramThreadIdLabel')}
                  </span>
                  <input
                    id="ch-tg-thread-id"
                    name="thread_id"
                    value={threadId}
                    onInput={(e) => setThreadId(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>
              </div>
              <label htmlFor="ch-tg-api-base" class="block space-y-1">
                <span class="font-medium text-slate-700 dark:text-slate-300">
                  {t.value('telegramApiBaseLabel')}
                </span>
                <input
                  id="ch-tg-api-base"
                  name="api_base_url"
                  value={apiBaseUrl}
                  onInput={(e) => setApiBaseUrl(e.target.value)}
                  class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                />
              </label>
            </div>
          )}

          {channelType === 'zalo_bot' && (
            <div class="space-y-2.5 p-3 rounded-xl bg-slate-50 dark:bg-black/25 border border-slate-200 dark:border-emerald-950/50">
              <label htmlFor="ch-zb-url" class="block space-y-1">
                <span class="font-medium text-slate-700 dark:text-slate-300">
                  {t.value('zaloWebhookUrlLabel')}
                </span>
                <input
                  id="ch-zb-url"
                  name="webhook_url"
                  required
                  value={webhookUrl}
                  onInput={(e) => setWebhookUrl(e.target.value)}
                  placeholder="https://bot.example.com/zalo/send"
                  class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                />
              </label>
              <label htmlFor="ch-zb-chat-id" class="block space-y-1">
                <span class="font-medium text-slate-700 dark:text-slate-300">Chat ID</span>
                <input
                  id="ch-zb-chat-id"
                  name="zalo_chat_id"
                  value={chatId}
                  onInput={(e) => setChatId(e.target.value)}
                  class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                />
              </label>
            </div>
          )}

          {channelType === 'zalo_oa' && (
            <div class="space-y-2.5 p-3 rounded-xl bg-slate-50 dark:bg-black/25 border border-slate-200 dark:border-emerald-950/50">
              <label htmlFor="ch-zoa-token" class="block space-y-1">
                <span class="font-medium text-slate-700 dark:text-slate-300">
                  {t.value('zaloAccessTokenLabel')}
                </span>
                <input
                  id="ch-zoa-token"
                  name="access_token"
                  autoComplete="new-password"
                  type="password"
                  required={!isEdit}
                  value={accessToken}
                  onInput={(e) => setAccessToken(e.target.value)}
                  class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                />
              </label>
              <label htmlFor="ch-zoa-recipient" class="block space-y-1">
                <span class="font-medium text-slate-700 dark:text-slate-300">
                  {t.value('zaloRecipientIdLabel')}
                </span>
                <input
                  id="ch-zoa-recipient"
                  name="recipient_id"
                  required
                  value={recipientId}
                  onInput={(e) => setRecipientId(e.target.value)}
                  class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                />
              </label>
              <label htmlFor="ch-zoa-api-url" class="block space-y-1">
                <span class="font-medium text-slate-700 dark:text-slate-300">API URL</span>
                <input
                  id="ch-zoa-api-url"
                  name="zalo_api_url"
                  value={zaloApiUrl}
                  onInput={(e) => setZaloApiUrl(e.target.value)}
                  class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                />
              </label>
            </div>
          )}

          {channelType === 'zalo_bridge' && (
            <div class="space-y-2.5 p-3 rounded-xl bg-slate-50 dark:bg-black/25 border border-slate-200 dark:border-emerald-950/50">
              <label htmlFor="ch-zbr-url" class="block space-y-1">
                <span class="font-medium text-slate-700 dark:text-slate-300">
                  {t.value('zaloBridgeUrlLabel')}
                </span>
                <input
                  id="ch-zbr-url"
                  name="bridge_url"
                  required
                  value={bridgeUrl}
                  onInput={(e) => setBridgeUrl(e.target.value)}
                  placeholder="http://127.0.0.1:3000/api/send"
                  class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                />
              </label>
              <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
                <label htmlFor="ch-zbr-recipient" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('zaloRecipientIdLabel')}
                  </span>
                  <input
                    id="ch-zbr-recipient"
                    name="bridge_recipient_id"
                    value={recipientId}
                    onInput={(e) => setRecipientId(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>
                <label htmlFor="ch-zbr-token" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('zaloBridgeTokenLabel')}
                  </span>
                  <input
                    id="ch-zbr-token"
                    name="bridge_token"
                    autoComplete="new-password"
                    type="password"
                    value={bridgeToken}
                    onInput={(e) => setBridgeToken(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>
              </div>
            </div>
          )}

          {(channelType === 'discord' || channelType === 'webhook') && (
            <div class="space-y-2.5 p-3 rounded-xl bg-slate-50 dark:bg-black/25 border border-slate-200 dark:border-emerald-950/50">
              <label htmlFor="ch-wh-url" class="block space-y-1">
                <span class="font-medium text-slate-700 dark:text-slate-300">
                  {t.value('webhookUrlLabel')}
                </span>
                <input
                  id="ch-wh-url"
                  name="generic_webhook_url"
                  required
                  value={webhookUrl}
                  onInput={(e) => setWebhookUrl(e.target.value)}
                  placeholder="https://discord.com/api/webhooks/..."
                  class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                />
              </label>
              {channelType === 'webhook' && (
                <label htmlFor="ch-wh-secret" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('webhookSecretLabel')}
                  </span>
                  <input
                    id="ch-wh-secret"
                    name="hmac_secret"
                    autoComplete="new-password"
                    type="password"
                    value={hmacSecret}
                    onInput={(e) => setHmacSecret(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>
              )}
            </div>
          )}

          <label htmlFor="ch-cooldown" class="block space-y-1">
            <span class="font-medium text-slate-700 dark:text-slate-300">
              {t.value('channelCooldownLabel')}
            </span>
            <input
              id="ch-cooldown"
              name="cooldown_secs"
              type="number"
              min="0"
              max="3600"
              value={cooldownSecs}
              onInput={(e) => setCooldownSecs(e.target.value)}
              class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white"
            />
          </label>

          <div class="space-y-2">
            <label htmlFor="ch-attach-snapshot" class="flex items-center gap-2 text-slate-700 dark:text-slate-300 cursor-pointer">
              <input
                id="ch-attach-snapshot"
                name="attach_snapshot"
                type="checkbox"
                checked={attachSnapshot}
                onChange={(e) => setAttachSnapshot(e.currentTarget.checked)}
                class="accent-emerald-600"
              />
              <span>{t.value('channelAttachSnapshotLabel')}</span>
            </label>
            {channelType === 'telegram' && (
              <label htmlFor="ch-attach-clip" class="flex items-center gap-2 text-slate-700 dark:text-slate-300 cursor-pointer">
                <input
                  id="ch-attach-clip"
                  name="attach_clip"
                  type="checkbox"
                  checked={attachClip}
                  onChange={(e) => setAttachClip(e.currentTarget.checked)}
                  class="accent-emerald-600"
                />
                <span>{t.value('channelAttachClipLabel')}</span>
              </label>
            )}
            <label htmlFor="ch-enabled" class="flex items-center gap-2 text-slate-700 dark:text-slate-300 cursor-pointer">
              <input
                id="ch-enabled"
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
