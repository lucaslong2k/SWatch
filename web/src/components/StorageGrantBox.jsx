import { useEffect, useRef, useState } from 'preact/hooks';
import { Check, Copy, Terminal } from 'lucide-preact';
import { pushToast, t } from '../state/appStore.js';
import { copyTextToClipboard } from '../utils/clipboard.js';

export function StorageGrantBox({ command, message }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef(null);

  useEffect(() => () => {
    if (timerRef.current) clearTimeout(timerRef.current);
  }, []);

  if (!command) return null;

  const handleCopy = async () => {
    try {
      const ok = await copyTextToClipboard(command);
      if (ok) {
        setCopied(true);
        pushToast(t.value('copiedCommandBtn'), 'info');
        if (timerRef.current) clearTimeout(timerRef.current);
        timerRef.current = setTimeout(() => setCopied(false), 2000);
      } else {
        pushToast(t.value('copyFailedToast'), 'error');
      }
    } catch {
      pushToast(t.value('copyFailedToast'), 'error');
    }
  };

  return (
    <div
      role="alert"
      class="p-3.5 rounded-xl border border-amber-500/45 bg-amber-500/10 text-amber-900 dark:text-amber-100 space-y-2.5 text-xs"
    >
      <div class="flex items-start gap-2">
        <Terminal class="w-4 h-4 shrink-0 mt-0.5 text-amber-600 dark:text-amber-400" />
        <div class="space-y-1 min-w-0">
          <div class="font-bold">{t.value('storagePermissionTitle')}</div>
          {message && <div class="text-[11px] opacity-90 break-words">{message}</div>}
          <div class="text-[11px] opacity-85">{t.value('storagePermissionDesc')}</div>
        </div>
      </div>
      <div class="flex items-center gap-2 rounded-lg bg-slate-900 text-emerald-300 px-3 py-2 font-mono text-[11px]">
        <code class="flex-1 min-w-0 break-all select-all">{command}</code>
        <button
          type="button"
          onClick={handleCopy}
          class="shrink-0 inline-flex items-center gap-1 px-2.5 py-1 rounded-md bg-white/10 hover:bg-white/20 text-white font-sans text-[11px] font-semibold cursor-pointer"
        >
          {copied ? <Check class="w-3.5 h-3.5 text-emerald-400" /> : <Copy class="w-3.5 h-3.5" />}
          <span>{copied ? t.value('copiedCommandBtn') : t.value('copyCommandBtn')}</span>
        </button>
      </div>
    </div>
  );
}
