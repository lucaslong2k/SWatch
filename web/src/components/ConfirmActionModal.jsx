import { useEffect } from 'preact/hooks';
import { AlertTriangle, X } from 'lucide-preact';
import { t } from '../state/appStore.js';

const TITLE_ID = 'confirm-action-modal-title';

export function ConfirmActionModal({
  open,
  title,
  message,
  itemLabel = '',
  confirmLabel,
  cancelLabel,
  tone = 'danger',
  busy = false,
  onConfirm,
  onCancel,
}) {
  useEffect(() => {
    if (!open) return undefined;
    const onKeyDown = (e) => {
      if (e.key === 'Escape' && !busy) {
        onCancel?.();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [open, busy, onCancel]);

  if (!open) return null;

  const isDanger = tone === 'danger';
  const resolvedCancel = cancelLabel || t.value('cancel');
  const resolvedConfirm = confirmLabel || t.value('deleteBtn');

  return (
    <div
      class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
      onClick={() => {
        if (!busy) onCancel?.();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={TITLE_ID}
        onClick={(e) => e.stopPropagation()}
        class="w-full max-w-md max-h-[90dvh] flex flex-col min-w-0 rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden"
      >
        <div class="flex items-center justify-between gap-2 px-5 py-4 border-b border-slate-200 dark:border-slate-800 shrink-0">
          <h3
            id={TITLE_ID}
            class="font-bold text-base text-slate-900 dark:text-white flex items-center gap-2 min-w-0"
          >
            {isDanger && <AlertTriangle class="w-4 h-4 text-rose-500 shrink-0" />}
            <span class="truncate">{title}</span>
          </h3>
          <button
            type="button"
            disabled={busy}
            aria-label={resolvedCancel}
            onClick={() => {
              if (!busy) onCancel?.();
            }}
            class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 disabled:opacity-50 shrink-0 cursor-pointer"
          >
            <X class="w-4 h-4" />
          </button>
        </div>

        <div class="p-5 overflow-y-auto space-y-3 text-xs">
          <p class="text-slate-600 dark:text-slate-300 leading-relaxed break-words">{message}</p>
          {itemLabel && (
            <div class="p-3 rounded-xl bg-slate-50 dark:bg-white/[0.03] border border-slate-200 dark:border-slate-800 font-semibold text-slate-900 dark:text-white break-words">
              {itemLabel}
            </div>
          )}
        </div>

        <div class="flex flex-wrap justify-end gap-2 px-5 py-3.5 border-t border-slate-200 dark:border-slate-800 bg-slate-50/50 dark:bg-white/[0.02] shrink-0">
          <button
            type="button"
            disabled={busy}
            onClick={() => {
              if (!busy) onCancel?.();
            }}
            class="h-9 px-4 rounded-xl text-xs font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-100 dark:hover:bg-white/10 disabled:opacity-50 cursor-pointer"
          >
            {resolvedCancel}
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={() => onConfirm?.()}
            class={`h-9 px-4 rounded-xl text-xs font-semibold text-white disabled:opacity-60 cursor-pointer ${
              isDanger
                ? 'bg-rose-600 hover:bg-rose-700'
                : 'bg-brand-500 hover:bg-brand-600'
            }`}
          >
            {busy ? t.value('loadingLabel') : resolvedConfirm}
          </button>
        </div>
      </div>
    </div>
  );
}
