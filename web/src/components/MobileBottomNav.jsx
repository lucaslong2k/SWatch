import { LayoutDashboard, Monitor, Plus, Video } from 'lucide-preact';
import { currentPage, t } from '../state/appStore.js';
import { handleLinkClick, pathForPage } from '../utils/router.js';

export function MobileBottomNav() {
  const items = [
    { id: 'overview', label: t.value('navOverview'), icon: LayoutDashboard },
    { id: 'live', label: t.value('navLiveView'), icon: Monitor },
    { id: 'cameras', label: t.value('navCameras'), icon: Video },
  ];
  return (
    <nav aria-label={t.value('navOverview')} class="sw-bottom-nav lg:hidden fixed bottom-0 inset-x-0 z-30 border-t border-emerald-950/10 dark:border-white/10 bg-white/90 dark:bg-[#111a2e]/92 backdrop-blur-xl">
      <div class="grid grid-cols-4 max-w-md mx-auto">
        {items.map((item) => {
          const Icon = item.icon;
          const active = currentPage.value === item.id;
          const href = pathForPage(item.id);
          return (
            <a key={item.id} href={href} onClick={(e) => handleLinkClick(e, href)}
              aria-current={active ? 'page' : undefined}
              class={`min-h-14 flex flex-col items-center justify-center gap-0.5 text-[11px] font-bold transition-colors ${active ? 'text-emerald-600 dark:text-emerald-400' : 'text-slate-500 dark:text-slate-400'}`}>
              <Icon class="w-5 h-5" />
              <span class="truncate max-w-full px-1">{item.label}</span>
            </a>
          );
        })}
        <a href="/cameras?add=1" onClick={(e) => handleLinkClick(e, '/cameras?add=1')}
          class="min-h-14 flex flex-col items-center justify-center gap-0.5 text-[11px] font-bold text-emerald-600 dark:text-emerald-400">
          <span class="w-8 h-8 -my-0.5 rounded-full sw-primary text-white flex items-center justify-center"><Plus class="w-5 h-5" /></span>
          <span>{t.value('addCameraWizard')}</span>
        </a>
      </div>
    </nav>
  );
}
