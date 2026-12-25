import { useEffect, useState } from 'preact/hooks';
import {
  alertModeState,
  applyCameraStatusEvent,
  authChecked,
  authUser,
  currentPage,
  dismissToast,
  kioskMode,
  lastOffsiteSync,
  liveEvents,
  locale,
  mustChangePassword,
  pushToast,
  refreshHardwareHealth,
  refreshPlugins,
  refreshSession,
  refreshStorageVolumes,
  refreshUpdateStatus,
  scheduleOverviewRefresh,
  showBackupModal,
  showUsersModal,
  t,
  toasts,
  unreadEventsCount,
} from './state/appStore.js';
import { SidebarNav } from './components/SidebarNav.jsx';
import { TopHeader } from './components/TopHeader.jsx';
import { MobileBottomNav } from './components/MobileBottomNav.jsx';
import { PowerAndDiskHealthBanner } from './components/PowerAndDiskHealthBanner.jsx';
import { LazyView } from './components/LazyView.jsx';
import { ForcePasswordChangeModal } from './components/ForcePasswordChangeModal.jsx';
import { LoginPage } from './pages/LoginPage.jsx';
import { connectEventsSocket } from './utils/wsClient.js';
import { isLocaleLoaded } from './utils/i18n.js';
import { localizeEventType } from './utils/statusLocalizer.js';
import {
  initInitialRouteState,
  parseLocation,
  syncRouteWithLocation,
} from './utils/router.js';

const loadOverviewPage = () => import('./pages/OverviewPage.jsx');
const loadLiveViewPage = () => import('./pages/LiveViewPage.jsx');
const loadPlaybackPage = () => import('./pages/PlaybackPage.jsx');
const loadEventsPage = () => import('./pages/EventsPage.jsx');
const loadCamerasPage = () => import('./pages/CamerasPage.jsx');
const loadRecordingsListPage = () => import('./pages/RecordingsListPage.jsx');
const loadStoragePage = () => import('./pages/StoragePage.jsx');
const loadHealthPage = () => import('./pages/HealthPage.jsx');
const loadPluginsPage = () => import('./pages/PluginsPage.jsx');
const loadNotificationsPage = () => import('./pages/NotificationsPage.jsx');
const loadSettingsPage = () => import('./pages/SettingsPage.jsx');
const loadPublicSharePage = () => import('./pages/PublicSharePage.jsx');
const loadConfigBackupModal = () => import('./components/ConfigBackupModal.jsx');
const loadUserRbacModal = () => import('./components/UserRbacModal.jsx');

initInitialRouteState();

const PAGE_LOADERS = {
  overview: { loader: loadOverviewPage, exportName: 'OverviewPage' },
  live: { loader: loadLiveViewPage, exportName: 'LiveViewPage' },
  timeline: { loader: loadPlaybackPage, exportName: 'PlaybackPage' },
  events: { loader: loadEventsPage, exportName: 'EventsPage' },
  cameras: { loader: loadCamerasPage, exportName: 'CamerasPage' },
  recordings: { loader: loadRecordingsListPage, exportName: 'RecordingsListPage' },
  storage: { loader: loadStoragePage, exportName: 'StoragePage' },
  health: { loader: loadHealthPage, exportName: 'HealthPage' },
  plugins: { loader: loadPluginsPage, exportName: 'PluginsPage' },
  notifications: { loader: loadNotificationsPage, exportName: 'NotificationsPage' },
  settings: { loader: loadSettingsPage, exportName: 'SettingsPage' },
};

export function App() {
  const [mobileNavOpen, setMobileNavOpen] = useState(false);

  const parsedInitial = parseLocation();
  const shareToken = parsedInitial.page === 'public_share' ? parsedInitial.shareToken : null;

  useEffect(() => {
    if (!shareToken) {
      refreshSession();
    }
  }, [Boolean(shareToken)]);

  useEffect(() => {
    if (shareToken) return undefined;
    const onPopState = () => {
      if (authChecked.value && authUser.value) {
        syncRouteWithLocation({
          role: authUser.value.user?.role,
          onRedirectNotice: (key) => pushToast(t.value(key), 'info'),
        });
      } else {
        initInitialRouteState();
      }
    };
    window.addEventListener('popstate', onPopState);
    return () => window.removeEventListener('popstate', onPopState);
  }, [Boolean(shareToken)]);

  useEffect(() => {
    if (shareToken || !authChecked.value || !authUser.value) return;
    syncRouteWithLocation({
      role: authUser.value.user?.role,
      onRedirectNotice: (key) => pushToast(t.value(key), 'info'),
    });
  }, [Boolean(shareToken), authChecked.value, authUser.value?.user?.role, currentPage.value]);

  useEffect(() => {
    if (shareToken || !authUser.value || mustChangePassword.value) return undefined;
    const lastStorageToastAt = new Map();
    const pushStorageToastOnce = (key, msg) => {
      const now = Date.now();
      const prev = lastStorageToastAt.get(key) || 0;
      if (now - prev < 60_000) return;
      lastStorageToastAt.set(key, now);
      pushToast(msg, 'error');
    };
    const hardwareToastMap = {
      PowerAcLost: 'powerAcLostToast',
      EmergencyBatteryFlushTriggered: 'emergencyBatteryFlushToast',
      ThermalWarning: 'thermalWarningToast',
      DiskSmartWarning: 'diskSmartWarningToast',
    };
    return connectEventsSocket((ev) => {
      if (ev?.type === 'CameraStatusChanged' || ev?.event === 'camera_status_changed') {
        applyCameraStatusEvent(ev);
      } else if (ev?.type === 'CameraConnected') {
        applyCameraStatusEvent({ ...ev, status: ev.status || 'recording' });
        scheduleOverviewRefresh();
      } else if (ev?.type === 'CameraSignalLost') {
        applyCameraStatusEvent({ ...ev, status: 'offline' });
        scheduleOverviewRefresh();
      } else if (ev?.type === 'CameraEvent') {
        liveEvents.value = [ev, ...liveEvents.value].slice(0, 50);
        unreadEventsCount.value += 1;
        const evLabel = localizeEventType(ev.label || ev.event_type, locale.value);
        pushToast(t.value('cameraEventToast', { id: ev.camera_id, label: evLabel }), 'info');
      } else if (ev?.type === 'AlertModeChanged') {
        alertModeState.value = {
          ...(alertModeState.value || {}),
          alert_mode: ev.alert_mode,
          alerts_snoozed_until_ms: ev.alerts_snoozed_until_ms,
          is_snoozed: ev.is_snoozed,
        };
      } else if (
        ev?.type === 'PowerAcLost' ||
        ev?.type === 'PowerAcRestored' ||
        ev?.type === 'EmergencyBatteryFlushTriggered' ||
        ev?.type === 'ThermalWarning' ||
        ev?.type === 'DiskSmartWarning'
      ) {
        refreshHardwareHealth();
        if (ev.type !== 'PowerAcRestored') {
          const k = hardwareToastMap[ev.type];
          pushStorageToastOnce(`hw:${ev.type}`, k ? t.value(k) : ev.type);
        }
      } else if (ev?.type === 'StorageVolumeOffline' || ev?.type === 'StorageFloorReached') {
        refreshStorageVolumes();
        scheduleOverviewRefresh();
        const label =
          ev.type === 'StorageFloorReached'
            ? t.value('storageFloorReachedToast')
            : t.value('storageVolumeOfflineToast');
        const suffix = ev.mount_path ? ` (${ev.mount_path})` : '';
        pushStorageToastOnce(`${ev.type}:${ev.mount_path || ''}`, `${label}${suffix}`);
      } else if (ev?.type === 'PluginCircuitOpened') {
        refreshPlugins();
        pushToast(`${ev.plugin_name}: ${ev.last_error}`, 'error');
      } else if (ev?.type === 'OffsiteSyncUpdated') {
        lastOffsiteSync.value = ev;
      } else if (ev?.type === 'UpdateStatusChanged') {
        refreshUpdateStatus();
        if (ev.state === 'rejected' || ev.state === 'rolled_back') {
          pushToast(
            ev.state === 'rejected'
              ? t.value('updateRejectedBannerTitle')
              : t.value('updateRolledBackBannerTitle'),
            'error',
          );
        } else if (ev.state === 'awaiting_confirmation' || ev.state === 'docker_manual') {
          pushToast(
            t.value('updateAvailableToast', { version: ev.latest_version || '' }),
            'info',
          );
        }
      }
    });
  }, [Boolean(authUser.value), Boolean(shareToken), mustChangePassword.value]);

  useEffect(() => {
    if (!shareToken && !mustChangePassword.value && authUser.value?.user?.role === 'admin') {
      refreshUpdateStatus();
    }
  }, [authUser.value?.user?.role, Boolean(shareToken), mustChangePassword.value]);

  const localeReady = isLocaleLoaded(locale.value);

  if (shareToken) {
    if (!localeReady) {
      return (
        <div class="min-h-[100dvh] flex items-center justify-center text-sm font-semibold text-emerald-100 bg-[#08100c]">
          SWatch NVR...
        </div>
      );
    }
    return (
      <LazyView
        loader={loadPublicSharePage}
        exportName="PublicSharePage"
        componentProps={{ token: shareToken }}
      />
    );
  }

  if (!authChecked.value || !localeReady) {
    return (
      <div class="min-h-[100dvh] flex items-center justify-center text-sm font-semibold text-emerald-100 bg-[#08100c]">
        SWatch NVR...
      </div>
    );
  }

  if (!authUser.value) {
    return <LoginPage />;
  }

  if (mustChangePassword.value) {
    return (
      <div class="min-h-[100dvh]">
        <ForcePasswordChangeModal />
      </div>
    );
  }

  const page = currentPage.value;
  const activeRoute = PAGE_LOADERS[page] || PAGE_LOADERS.overview;
  const isKiosk = kioskMode.value;

  return (
    <div class="min-h-[100dvh] flex text-slate-900 dark:text-slate-100">
      {!isKiosk && (
        <SidebarNav mobileOpen={mobileNavOpen} onClose={() => setMobileNavOpen(false)} />
      )}

      <div class="flex-1 flex flex-col min-w-0">
        {!isKiosk && <TopHeader onOpenMobileNav={() => setMobileNavOpen(true)} />}
        <main
          class={
            isKiosk
              ? 'flex-1 p-2 sm:p-3 w-full min-w-0'
              : 'sw-main-pad flex-1 p-4 sm:p-6 lg:p-8 max-w-7xl w-full mx-auto min-w-0'
          }
        >
          {!isKiosk && <PowerAndDiskHealthBanner />}
          <LazyView loader={activeRoute.loader} exportName={activeRoute.exportName} />
        </main>
      </div>

      {showBackupModal.value && (
        <LazyView
          loader={loadConfigBackupModal}
          exportName="ConfigBackupModal"
          componentProps={{
            onClose: () => {
              showBackupModal.value = false;
            },
          }}
          fallback={null}
        />
      )}
      {showUsersModal.value && (
        <LazyView
          loader={loadUserRbacModal}
          exportName="UserRbacModal"
          componentProps={{
            onClose: () => {
              showUsersModal.value = false;
            },
          }}
          fallback={null}
        />
      )}

      {!isKiosk && <MobileBottomNav />}
      <div
        role="region"
        aria-live="polite"
        class="fixed bottom-4 inset-x-3 sm:left-auto sm:right-4 z-50 space-y-2 sm:max-w-xs sm:w-full pointer-events-none"
      >
        {toasts.value.map((toast) => (
          <div
            key={toast.id}
            role={toast.kind === 'error' ? 'alert' : 'status'}
            class={`flex items-start justify-between gap-2 px-4 py-2.5 rounded-xl text-xs font-semibold shadow-lg border pointer-events-auto ${
              toast.kind === 'error'
                ? 'bg-rose-600 text-white border-rose-500'
                : 'bg-slate-900 dark:bg-emerald-900 text-white border-slate-700'
            }`}
          >
            <span class="min-w-0 break-words flex-1">{toast.message}</span>
            <button
              type="button"
              onClick={() => dismissToast(toast.id)}
              aria-label={t.value('ariaDismiss')}
              class="shrink-0 opacity-75 hover:opacity-100 leading-none cursor-pointer"
            >
              ✕
            </button>
          </div>
        ))}
      </div>
    </div>
  );
}
