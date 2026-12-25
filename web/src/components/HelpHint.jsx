import { useEffect, useRef, useState } from 'preact/hooks';
import { locale } from '../state/appStore.js';
import { translate } from '../utils/i18n.js';

/**
 * Subtle round "!" help button with an accessible popover.
 * Props: titleKey, bodyKey (i18n keys), align ('left' | 'right').
 */
export function HelpHint({ titleKey, bodyKey, align = 'left' }) {
  const t = (k) => translate(locale.value, k);
  const [open, setOpen] = useState(false);
  const rootRef = useRef(null);

  useEffect(() => {
    if (!open) return undefined;
    const onKey = (e) => {
      if (e.key === 'Escape') setOpen(false);
    };
    const onPointer = (e) => {
      if (rootRef.current && !rootRef.current.contains(e.target)) setOpen(false);
    };
    window.addEventListener('keydown', onKey);
    window.addEventListener('pointerdown', onPointer);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('pointerdown', onPointer);
    };
  }, [open]);

  return (
    <span ref={rootRef} class="relative inline-flex shrink-0 align-middle">
      <button
        type="button"
        aria-label={`${t('helpLabel')}: ${t(titleKey)}`}
        aria-expanded={open}
        title={t('helpLabel')}
        onClick={() => setOpen((v) => !v)}
        class="w-5 h-5 rounded-full border border-slate-300/70 dark:border-white/20 bg-slate-100/60 dark:bg-white/5 text-slate-400 dark:text-slate-500 hover:text-emerald-600 hover:border-emerald-400 dark:hover:text-emerald-300 text-[11px] font-bold leading-none flex items-center justify-center opacity-60 hover:opacity-100 focus:opacity-100 transition cursor-pointer"
      >
        !
      </button>
      {open && (
        <span
          role="dialog"
          aria-label={t(titleKey)}
          class={`absolute top-7 z-50 w-72 max-w-[calc(100vw-2rem)] rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-xl p-4 text-left ${
            align === 'right' ? 'right-0' : 'left-0'
          }`}
        >
          <span class="flex items-start justify-between gap-3">
            <span class="text-sm font-bold text-slate-900 dark:text-white">{t(titleKey)}</span>
            <button
              type="button"
              aria-label={t('helpClose')}
              onClick={() => setOpen(false)}
              class="text-slate-400 hover:text-slate-700 dark:hover:text-white text-sm leading-none cursor-pointer"
            >
              ×
            </button>
          </span>
          <span class="block mt-1.5 text-xs leading-relaxed text-slate-600 dark:text-slate-300">
            {t(bodyKey)}
          </span>
        </span>
      )}
    </span>
  );
}
