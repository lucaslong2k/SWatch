import { useEffect, useState } from 'preact/hooks';
import { X, Download, Upload } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { pushToast, refreshOverview, t } from '../state/appStore.js';

export function ConfigBackupModal({ onClose }) {
  const [restoring, setRestoring] = useState(false);
  const [selectedFile, setSelectedFile] = useState(null);
  const [restoreError, setRestoreError] = useState('');

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === 'Escape' && !restoring) onClose?.();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [restoring, onClose]);

  const handleDownload = () => {
    window.location.href = '/api/v1/system/config-backup';
  };

  const handleRestore = async () => {
    if (!selectedFile) return;
    setRestoring(true);
    setRestoreError('');
    try {
      const text = await selectedFile.text();
      let parsed;
      try {
        parsed = JSON.parse(text);
      } catch {
        const msg = t.value('errInvalidBackupJson');
        setRestoreError(msg);
        pushToast(msg, 'error');
        return;
      }
      const res = await apiRequest('/api/v1/system/config-restore', {
        method: 'POST',
        body: parsed,
        timeoutMs: 60_000,
      });
      pushToast(
        t.value('configRestoredToast', {
          cameras: res.cameras_restored,
          volumes: res.volumes_restored,
        }),
        'info',
      );
      await refreshOverview();
      onClose();
    } catch (err) {
      setRestoreError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setRestoring(false);
    }
  };

  return (
    <div
      class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
      onClick={() => {
        if (!restoring) onClose?.();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="backup-modal-title"
        onClick={(e) => e.stopPropagation()}
        class="w-full max-w-lg max-h-[90dvh] flex flex-col rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden"
      >
        <div class="flex items-center justify-between px-5 py-4 border-b border-slate-200 dark:border-slate-800 shrink-0">
          <h3 id="backup-modal-title" class="font-bold text-base text-slate-900 dark:text-white truncate">
            {t.value('backupModalTitle')}
          </h3>
          <button
            type="button"
            disabled={restoring}
            onClick={onClose}
            aria-label={t.value('close')}
            class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 disabled:opacity-50 cursor-pointer"
          >
            <X class="w-4 h-4" />
          </button>
        </div>

        <div class="p-5 overflow-y-auto space-y-5">
          <button
            type="button"
            onClick={handleDownload}
            class="h-10 w-full inline-flex items-center justify-center gap-2 px-4 rounded-xl text-sm font-semibold bg-brand-500 text-white hover:bg-brand-600 cursor-pointer"
          >
            <Download class="w-4 h-4" />
            <span>{t.value('exportConfigBtn')}</span>
          </button>

          <div class="border-t border-slate-200 dark:border-slate-800 pt-4 space-y-3">
            <label htmlFor="restore-config-file" class="block text-xs font-semibold text-slate-600 dark:text-slate-300">
              {t.value('restoreConfigLabel')}
            </label>
            <input
              id="restore-config-file"
              name="restore_config_file"
              type="file"
              accept="application/json,.json"
              onChange={(e) => {
                setSelectedFile(e.target.files?.[0] || null);
                setRestoreError('');
              }}
              class="block w-full text-xs text-slate-500 file:mr-3 file:py-2 file:px-3 file:rounded-lg file:border-0 file:bg-slate-100 dark:file:bg-slate-800 file:text-slate-700 dark:file:text-slate-200"
            />
            {restoreError && (
              <div
                role="alert"
                class="p-2.5 rounded-xl bg-rose-500/10 border border-rose-500/30 text-xs font-medium text-rose-700 dark:text-rose-300"
              >
                {restoreError}
              </div>
            )}
            <button
              type="button"
              disabled={!selectedFile || restoring}
              onClick={handleRestore}
              class="h-10 w-full inline-flex items-center justify-center gap-2 px-4 rounded-xl text-sm font-semibold border border-brand-500 text-brand-700 dark:text-brand-300 hover:bg-brand-500/10 disabled:opacity-50 cursor-pointer"
            >
              <Upload class="w-4 h-4" />
              <span>{t.value('restoreConfigBtn')}</span>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
