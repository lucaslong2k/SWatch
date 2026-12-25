import { useEffect } from 'preact/hooks';
import {
  Activity,
  Bell,
  BellRing,
  Clock,
  Cpu,
  Film,
  HardDrive,
  LayoutDashboard,
  LogOut,
  Monitor,
  Settings,
  ShieldCheck,
  Video,
  X,
} from 'lucide-preact';
import {
  authUser,
  currentPage,
  logout,
  showUsersModal,
  t,
  unreadEventsCount,
} from '../state/appStore.js';
import { handleLinkClick, pathForPage } from '../utils/router.js';

export function SidebarNav({ mobileOpen, onClose }) {
  const userRole = authUser.value?.user?.role;
  const isAdmin = userRole === 'admin';
  const isOperatorOrAdmin = userRole === 'admin' || userRole === 'operator';

  useEffect(() => {
    if (!mobileOpen) return undefined;
    const onKeyDown = (e) => {
      if (e.key === 'Escape') onClose?.();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [mobileOpen, onClose]);

  const items = [
    { id: 'overview', label: t.value('navOverview'), icon: LayoutDashboard },
    { id: 'live', label: t.value('navLiveView'), icon: Monitor },
    { id: 'timeline', label: t.value('navTimeline'), icon: Clock },
    { id: 'events', label: t.value('navEvents'), icon: Bell, badge: unreadEventsCount.value },
    { id: 'cameras', label: t.value('navCameras'), icon: Video },
    { id: 'recordings', label: t.value('navRecordings'), icon: Film },
    { id: 'storage', label: t.value('navStorage'), icon: HardDrive },
    { id: 'health', label: t.value('navHealth'), icon: Activity },
    ...(isAdmin ? [{ id: 'plugins', label: t.value('navPlugins'), icon: Cpu }] : []),
    ...(isOperatorOrAdmin
      ? [{ id: 'notifications', label: t.value('navNotifications'), icon: BellRing }]
      : []),
    ...(isAdmin ? [{ id: 'settings', label: t.value('navSettings'), icon: Settings }] : []),
  ];

  return (
    <>
      {mobileOpen && (
        <div class="fixed inset-0 z-30 bg-black/50 lg:hidden" onClick={onClose} />
      )}
      <aside
        class={`fixed inset-y-0 left-0 z-40 w-[min(17.5rem,86vw)] shrink-0 border-r border-emerald-950/10 dark:border-emerald-300/10 bg-white/92 dark:bg-[#0c1510]/95 shadow-2xl shadow-emerald-950/20 lg:shadow-none backdrop-blur-xl flex flex-col transition-transform duration-200 lg:static lg:translate-x-0 ${
          mobileOpen ? 'translate-x-0' : '-translate-x-full'
        }`}
      >
        <div class="h-16 flex items-center justify-between px-4 sm:px-5 border-b border-slate-200 dark:border-emerald-950/60 shrink-0">
          <div class="flex items-center gap-2.5 min-w-0">
            <div class="w-10 h-10 rounded-2xl sw-primary text-white flex items-center justify-center font-extrabold tracking-tight">
              SW
            </div>
            <div class="min-w-0">
              <div class="font-extrabold text-[17px] tracking-tight text-slate-900 dark:text-white truncate">
                SWatch NVR
              </div>
              <div class="text-[11px] text-slate-500 dark:text-slate-400 truncate">
                {t.value('brandSubtitle')}
              </div>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label={t.value('close')}
            class="lg:hidden h-11 w-11 inline-flex items-center justify-center rounded-xl text-slate-500 hover:bg-slate-100 dark:hover:bg-slate-800 cursor-pointer"
          >
            <X class="w-4 h-4" />
          </button>
        </div>

        <nav class="flex-1 p-3 space-y-1.5 overflow-y-auto">
          {items.map((item) => {
            const Icon = item.icon;
            const active = currentPage.value === item.id;
            const href = pathForPage(item.id);
            return (
              <a
                key={item.id}
                href={href}
                onClick={(e) => handleLinkClick(e, href, onClose)}
                aria-current={active ? 'page' : undefined}
                class={`w-full flex items-center gap-3 min-h-11 px-3.5 py-2.5 rounded-2xl text-sm font-semibold transition-all duration-150 ${
                  active
                    ? 'bg-gradient-to-r from-brand-500 to-brand-600 text-white shadow-lg shadow-brand-600/25'
                    : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/5'
                }`}
              >
                <Icon class="w-4 h-4 shrink-0" />
                <span class="truncate flex-1 text-left">{item.label}</span>
                {item.badge > 0 && (
                  <span class="px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-rose-500 text-white">
                    {item.badge > 99 ? '99+' : item.badge}
                  </span>
                )}
              </a>
            );
          })}

          {isAdmin && (
            <button
              type="button"
              onClick={() => {
                showUsersModal.value = true;
                onClose();
              }}
              class="w-full flex items-center gap-3 min-h-11 px-3.5 py-2.5 rounded-2xl text-sm font-semibold text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/5 transition-colors cursor-pointer"
            >
              <ShieldCheck class="w-4 h-4 shrink-0" />
              <span class="truncate flex-1 text-left">{t.value('navAccess')}</span>
            </button>
          )}
        </nav>

        <div class="p-3 border-t border-slate-200 dark:border-emerald-950/60">
          <button
            type="button"
            onClick={logout}
            class="w-full flex items-center gap-3 min-h-11 px-3.5 py-2.5 rounded-2xl text-sm font-semibold text-rose-600 dark:text-rose-400 hover:bg-rose-500/10 transition-colors cursor-pointer"
          >
            <LogOut class="w-4 h-4 shrink-0" />
            <span>{t.value('logout')}</span>
          </button>
        </div>
      </aside>
    </>
  );
}
