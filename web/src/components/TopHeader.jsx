import { Menu, Sun, Moon, Languages, Download } from 'lucide-preact';
import {
  authUser,
  locale,
  showBackupModal,
  t,
  theme,
  toggleLocale,
  toggleTheme,
} from '../state/appStore.js';
import { AlertModeSnoozeBar } from './AlertModeSnoozeBar.jsx';
import { localizeRole } from '../utils/statusLocalizer.js';

export function TopHeader({ onOpenMobileNav }) {
  const user = authUser.value?.user;
  const isAdmin = user?.role === 'admin';

  return (
    <header class="sticky top-0 z-20 flex items-center justify-between gap-2 px-2.5 sm:px-6 h-16 border-b border-emerald-950/10 dark:border-emerald-300/10 bg-white/80 dark:bg-[#0c1510]/80 backdrop-blur-xl">
      <div class="flex items-center gap-2 min-w-0 flex-1">
        <button
          type="button"
          onClick={onOpenMobileNav}
          aria-label={t.value('ariaOpenMenu')}
          class="lg:hidden h-11 w-11 inline-flex items-center justify-center rounded-2xl border border-slate-200 dark:border-slate-800 text-slate-600 dark:text-slate-300 shrink-0 cursor-pointer"
        >
          <Menu class="w-4 h-4" />
        </button>
        <div class="text-xs sm:text-sm font-medium text-slate-500 dark:text-slate-400 truncate">
          {user ? `${user.username} (${localizeRole(user.role, locale.value)})` : 'SWatch'}
        </div>
      </div>

      <div class="flex items-center gap-1 sm:gap-2 shrink-0">
        <AlertModeSnoozeBar />

        {isAdmin && (
          <button
            type="button"
            onClick={() => {
              showBackupModal.value = true;
            }}
            title={t.value('backupRestoreBtn')}
            aria-label={t.value('backupRestoreBtn')}
            class="hidden sm:inline-flex h-11 sw-primary items-center justify-center gap-1.5 px-4 rounded-2xl text-xs font-bold text-white transition-colors cursor-pointer"
          >
            <Download class="w-3.5 h-3.5 shrink-0" />
            <span>{t.value('backupRestoreBtn')}</span>
          </button>
        )}

        <button
          type="button"
          onClick={toggleLocale}
          aria-label={t.value('ariaToggleLanguage')}
          class="h-11 inline-flex items-center justify-center gap-1 px-3 rounded-2xl text-xs font-semibold border border-slate-200 dark:border-slate-800 bg-slate-50 dark:bg-white/5 text-slate-700 dark:text-slate-200 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
        >
          <Languages class="w-3.5 h-3.5 shrink-0" />
          <span>{locale.value.toUpperCase()}</span>
        </button>

        <button
          type="button"
          onClick={toggleTheme}
          aria-label={t.value('ariaToggleTheme')}
          class="h-11 w-11 inline-flex items-center justify-center rounded-2xl border border-slate-200 dark:border-slate-800 bg-slate-50 dark:bg-white/5 text-slate-700 dark:text-slate-200 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
        >
          {theme.value === 'dark' ? <Sun class="w-4 h-4" /> : <Moon class="w-4 h-4" />}
        </button>
      </div>
    </header>
  );
}
