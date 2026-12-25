import { locale } from '../state/appStore.js';
import { localizeStatus } from '../utils/statusLocalizer.js';

const STYLES = {
  recording: 'bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30',
  online: 'bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30',
  completed: 'bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30',
  recovered: 'bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30',
  connecting: 'bg-sky-500/15 text-sky-700 dark:text-sky-300 border-sky-500/30',
  in_progress: 'bg-sky-500/15 text-sky-700 dark:text-sky-300 border-sky-500/30',
  full_paused: 'bg-rose-500/15 text-rose-700 dark:text-rose-300 border-rose-500/30',
  missing_meta: 'bg-rose-500/15 text-rose-700 dark:text-rose-300 border-rose-500/30',
  error: 'bg-rose-500/15 text-rose-700 dark:text-rose-300 border-rose-500/30',
  offline: 'bg-slate-500/15 text-slate-700 dark:text-slate-300 border-slate-500/30',
};

export function StatusBadge({ status, label }) {
  const cls = STYLES[status] || STYLES.offline;
  return (
    <span class={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-[11px] font-bold border whitespace-nowrap ${cls}`}>
      <span class={`w-1.5 h-1.5 rounded-full bg-current ${status === 'recording' || status === 'online' ? 'sw-live-dot' : ''}`} />
      {label || localizeStatus(status, locale.value)}
    </span>
  );
}
