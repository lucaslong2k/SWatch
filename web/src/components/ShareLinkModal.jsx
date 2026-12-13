import { useEffect, useRef, useState } from 'preact/hooks';
import { locale, pushToast } from '../state/appStore.js';
import { apiRequest } from '../utils/apiClient.js';
import { copyTextToClipboard } from '../utils/clipboard.js';
import { formatDateTimeMs } from '../utils/formatters.js';
import { translate } from '../utils/i18n.js';

export function ShareLinkModal({ cameraId, cameraName, fromMs, toMs, onClose, onCreated }) {
  const t = (k) => translate(locale.value, k);
  const [expiresInSecs, setExpiresInSecs] = useState(86400);
  const [password, setPassword] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [created, setCreated] = useState(null);
  const [copied, setCopied] = useState(false);
  const copyTimerRef = useRef(null);

  useEffect(() => () => {
    if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
  }, []);

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === 'Escape' && !submitting) onClose?.();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [submitting, onClose]);

  const handleSubmit = async (e) => {
    e.preventDefault();
    setSubmitting(true);
    try {
      const res = await apiRequest('/api/v1/share', {
        method: 'POST',
        body: {
          camera_id: Number(cameraId),
          start_time_ms: Number(fromMs),
          end_time_ms: Number(toMs),
          expires_in_secs: Number(expiresInSecs),
          password: password.trim() || null,
        },
      });
      setCreated(res);
      if (onCreated) onCreated(res);
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setSubmitting(false);
    }
  };

  const fullUrl = created ? `${window.location.origin}${created.share_url}` : '';

  const copyShareUrl = async () => {
    if (!fullUrl) return;
    try {
      const ok = await copyTextToClipboard(fullUrl);
      if (!ok) {
        pushToast(fullUrl, 'info');
        return;
      }
      setCopied(true);
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
      copyTimerRef.current = setTimeout(() => setCopied(false), 2000);
    } catch {
      pushToast(fullUrl, 'info');
    }
  };

  return (
    <div
      class="fixed inset-0 z-50 bg-black/60 flex items-center justify-center p-4"
      onClick={() => {
        if (!submitting) onClose?.();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="share-link-modal-title"
        onClick={(e) => e.stopPropagation()}
        class="w-full max-w-md max-h-[90dvh] overflow-y-auto rounded-2xl bg-white dark:bg-[#111a15] border border-slate-200 dark:border-emerald-950/70 shadow-2xl p-5 space-y-4"
      >
        <div class="flex items-center justify-between gap-2">
          <h2 id="share-link-modal-title" class="text-base font-bold text-slate-900 dark:text-white truncate">
            {t('shareModalTitle')}
          </h2>
          <button
            type="button"
            onClick={onClose}
            aria-label={t('close')}
            class="px-2 py-1 rounded-lg text-slate-500 hover:bg-slate-100 dark:hover:bg-slate-800 cursor-pointer"
          >
            ✕
          </button>
        </div>

        <div class="p-3 rounded-xl bg-slate-50 dark:bg-black/30 text-xs text-slate-600 dark:text-slate-300 space-y-1 min-w-0 break-words">
          <div class="font-semibold text-slate-900 dark:text-white">{cameraName}</div>
          <div class="tabular-nums">
            {formatDateTimeMs(fromMs, locale.value)} → {formatDateTimeMs(toMs, locale.value)}
          </div>
        </div>

        {!created ? (
          <form onSubmit={handleSubmit} class="space-y-3">
            <label htmlFor="share-expires" class="block text-xs font-medium text-slate-700 dark:text-slate-300 space-y-1">
              <span>{t('shareExpiresLabel')}</span>
              <select
                id="share-expires"
                name="expires_in_secs"
                value={String(expiresInSecs)}
                onChange={(e) => setExpiresInSecs(Number(e.target.value))}
                class="w-full px-3 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white text-sm"
              >
                <option value="3600">{t('shareExpires1h')}</option>
                <option value="86400">{t('shareExpires24h')}</option>
                <option value="604800">{t('shareExpires7d')}</option>
              </select>
            </label>

            <label htmlFor="share-password" class="block text-xs font-medium text-slate-700 dark:text-slate-300 space-y-1">
              <span>{t('sharePasswordLabel')}</span>
              <input
                id="share-password"
                name="share_password"
                autoComplete="new-password"
                type="password"
                value={password}
                onInput={(e) => setPassword(e.target.value)}
                placeholder={t('sharePasswordPlaceholder')}
                class="w-full px-3 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white text-sm"
              />
            </label>

            <div class="flex flex-wrap justify-end gap-2 pt-2">
              <button
                type="button"
                onClick={onClose}
                class="h-9 px-3.5 rounded-xl text-xs font-semibold border border-slate-200 dark:border-slate-700 text-slate-700 dark:text-slate-200 cursor-pointer"
              >
                {t('cancel')}
              </button>
              <button
                type="submit"
                disabled={submitting}
                class="h-9 px-4 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 disabled:opacity-50 cursor-pointer"
              >
                {t('shareCreateBtn')}
              </button>
            </div>
          </form>
        ) : (
          <div class="space-y-3">
            <div class="text-xs font-semibold text-emerald-600 dark:text-emerald-400">
              {t('shareUrlReady')}
            </div>
            <input
              id="share-created-url"
              name="share_url"
              aria-label={t('shareUrlReady')}
              type="text"
              readOnly
              value={fullUrl}
              onClick={(e) => e.currentTarget.select()}
              class="w-full px-3 py-2 rounded-lg border border-emerald-500/40 bg-emerald-500/5 text-slate-900 dark:text-emerald-200 font-mono text-xs"
            />
            <div class="flex justify-end gap-2">
              <button
                type="button"
                onClick={copyShareUrl}
                class="px-4 py-2 rounded-lg text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 cursor-pointer"
              >
                {copied ? t('shareCopied') : t('shareCopyBtn')}
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
