import { HelpHint } from '../components/HelpHint.jsx';
import { useEffect, useState } from 'preact/hooks';
import { Plus, Video } from 'lucide-preact';
import { MultiCamGrid } from '../components/MultiCamGrid.jsx';
import { CameraFilterBar, cameraMatchesFilter, sharedCameraFilter } from '../components/CameraFilterBar.jsx';
import { PtzJoystickPad } from '../components/PtzJoystickPad.jsx';
import {
  authUser,
  camerasList,
  kioskMode,
  lastCameraStatusEvent,
  locale,
  overviewData,
  pushToast,
  refreshOverview,
} from '../state/appStore.js';
import { apiRequest } from '../utils/apiClient.js';
import { translate } from '../utils/i18n.js';
import { loadLiveLayoutProfile, saveLiveLayoutProfile } from '../utils/kioskProfile.js';
import { createSingleFlight, startVisibilityAwareInterval } from '../utils/pollingScheduler.js';
import { navigate, replaceRouteQuery, routeQuery } from '../utils/router.js';
import { enterFullscreen, exitFullscreen, watchFullscreenExit } from '../utils/fullscreen.js';

function parseCamQueryParam(queryObj) {
  const raw = queryObj?.cam;
  if (!raw) return null;
  const n = Number(raw);
  return Number.isInteger(n) && n > 0 ? n : null;
}

export function LiveViewPage() {
  const t = (k) => translate(locale.value, k);
  const initialProfile = loadLiveLayoutProfile();
  const initialCamFromUrl = parseCamQueryParam(routeQuery.value);
  const [layout, setLayout] = useState(initialProfile.layout);
  const [userPinnedLayout, setUserPinnedLayout] = useState(
    Boolean(initialProfile.userPinnedLayout),
  );
  const [globalStream, setGlobalStream] = useState(initialProfile.globalStream);
  const [focusedCamId, setFocusedCamId] = useState(
    initialCamFromUrl || initialProfile.focusedCamId,
  );
  const [transportMode, setTransportMode] = useState('mse');
  const [whepFallbackMap, setWhepFallbackMap] = useState({});
  const [streamSeq, setStreamSeq] = useState(0);
  const [unmutedCamId, setUnmutedCamId] = useState(null);
  const [expandedCamId, setExpandedCamId] = useState(initialCamFromUrl);
  const [ptzCam, setPtzCam] = useState(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [camQuery, setCamQueryState] = useState(sharedCameraFilter.query);
  const [statusFilter, setStatusFilterState] = useState(sharedCameraFilter.status);
  const setCamQuery = (v) => { sharedCameraFilter.query = v; setCamQueryState(v); };
  const setStatusFilter = (v) => { sharedCameraFilter.status = v; setStatusFilterState(v); };
  const canManage = ['admin', 'operator'].includes(authUser.value?.user?.role);
  const cameras = camerasList.value || [];
  const whepAvailable = Boolean(overviewData.value?.go2rtc_whep_available);

  useEffect(() => {
    const camParam = parseCamQueryParam(routeQuery.value);
    if (camParam) {
      setFocusedCamId(camParam);
      setExpandedCamId(camParam);
    }
  }, [routeQuery.value?.cam]);

  useEffect(() => {
    if (!overviewData.value) {
      refreshOverview();
    }
  }, []);

  useEffect(() => {
    if (!whepAvailable && transportMode === 'whep') {
      setTransportMode('mse');
    }
  }, [whepAvailable, transportMode]);

  useEffect(() => {
    saveLiveLayoutProfile({
      layout,
      globalStream,
      focusedCamId,
      kiosk: kioskMode.value,
      userPinnedLayout,
    });
  }, [layout, globalStream, focusedCamId, kioskMode.value, userPinnedLayout]);

  const loadCameras = async () => {
    setLoading(true);
    setLoadError('');
    try {
      const res = await apiRequest('/api/v1/cameras');
      camerasList.value = res?.items || res || [];
    } catch (err) {
      setLoadError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadCameras();
  }, []);

  useEffect(() => {
    const hasConnecting = cameras.some(
      (cam) => (cam.runtime?.status || cam.status) === 'connecting',
    );
    if (!hasConnecting) return undefined;
    const pollConnecting = createSingleFlight(async () => {
      try {
        const res = await apiRequest('/api/v1/cameras');
        const list = res?.items || res || [];
        if (Array.isArray(list)) camerasList.value = list;
      } catch {
      }
    });
    return startVisibilityAwareInterval(pollConnecting, 2500, {
      runImmediately: false,
      refreshOnVisible: true,
    });
  }, [cameras.map((c) => `${c.id}:${c.status}`).join(','), lastCameraStatusEvent.value?.received_at_ms]);

  useEffect(() => {
    const onKeyDown = (e) => {
      const tag = e.target?.tagName;
      const typing = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
      if (!typing && (e.key === 'f' || e.key === 'F')) {
        toggleKioskRef.current?.();
        return;
      }
      if (e.key === 'Escape' && kioskMode.value) {
        kioskMode.value = false;
        exitFullscreen();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const toggleKioskRef = { current: null };
  const toggleKiosk = () => {
    const next = !kioskMode.value;
    kioskMode.value = next;
    watchFullscreenExit();
    if (next) {
      enterFullscreen(document.documentElement);
    } else {
      exitFullscreen();
    }
  };

  toggleKioskRef.current = toggleKiosk;
  const filteredCameras = cameras.filter((c) =>
    cameraMatchesFilter(c, camQuery, statusFilter),
  );
  const visibleCameras = expandedCamId
    ? cameras.filter((c) => c.id === expandedCamId)
    : filteredCameras;
  const smartAutoLayout =
    cameras.length <= 1 ? '1x1' : cameras.length <= 4 ? '2x2' : '3x3';
  const activeLayout = expandedCamId
    ? '1x1'
    : userPinnedLayout
      ? layout
      : smartAutoLayout;

  return (
    <div class="space-y-4">
      <div class="flex flex-col md:flex-row md:items-center justify-between gap-3">
        {!kioskMode.value && (
          <div class="min-w-0">
            <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white flex items-center gap-2">
              {t('liveTitle')} <HelpHint titleKey="helpLiveTitle" bodyKey="helpLiveBody" />
            </h1>
            <p class="text-xs text-slate-500 dark:text-slate-400 truncate">
              {t('liveSubtitle')}
            </p>
          </div>
        )}

        <div class="flex flex-wrap items-center gap-2">
          <div class="h-9 inline-flex items-center rounded-xl border border-slate-200 dark:border-emerald-950/60 overflow-hidden bg-white dark:bg-[#111a15] p-0.5">
            {['1x1', '2x2', '1+5', '3x3', '4x4'].map((grid) => (
              <button
                key={grid}
                type="button"
                aria-pressed={activeLayout === grid}
                onClick={() => {
                  setExpandedCamId(null);
                  replaceRouteQuery({ cam: null });
                  setLayout(grid);
                  setUserPinnedLayout(true);
                }}
                class={`h-full px-2.5 rounded-lg text-xs font-semibold transition cursor-pointer ${
                  activeLayout === grid
                    ? 'bg-emerald-600 text-white'
                    : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/5'
                }`}
              >
                {grid === '1+5' ? t('layoutFocus15') : grid}
              </button>
            ))}
          </div>

          <div class="h-9 inline-flex items-center rounded-xl border border-slate-200 dark:border-emerald-950/60 overflow-hidden bg-white dark:bg-[#111a15] p-0.5">
            {[
              { id: 'sub', label: t('streamSubSd') },
              { id: 'main', label: t('streamMainHd') },
            ].map((mode) => (
              <button
                key={mode.id}
                type="button"
                aria-pressed={globalStream === mode.id}
                onClick={() => {
                  setGlobalStream(mode.id);
                  setStreamSeq((n) => n + 1);
                }}
                class={`h-full px-2.5 rounded-lg text-xs font-semibold transition cursor-pointer ${
                  globalStream === mode.id
                    ? 'bg-emerald-600 text-white'
                    : 'text-slate-600 dark:text-slate-300'
                }`}
              >
                {mode.label}
              </button>
            ))}
          </div>

          {whepAvailable && (
            <div class="h-9 inline-flex items-center rounded-xl border border-slate-200 dark:border-emerald-950/60 overflow-hidden bg-white dark:bg-[#111a15] p-0.5">
              {[
                { id: 'mse', label: t('streamModeMse') },
                { id: 'whep', label: t('streamModeWhep') },
              ].map((tp) => (
                <button
                  key={tp.id}
                  type="button"
                  aria-pressed={transportMode === tp.id}
                  onClick={() => {
                    setWhepFallbackMap({});
                    setTransportMode(tp.id);
                  }}
                  class={`h-full px-2.5 rounded-lg text-xs font-semibold transition cursor-pointer ${
                    transportMode === tp.id
                      ? 'bg-sky-600 text-white'
                      : 'text-slate-600 dark:text-slate-300'
                  }`}
                >
                  {tp.label}
                </button>
              ))}
            </div>
          )}

          <button
            type="button"
            onClick={toggleKiosk}
            class="h-9 px-3 rounded-xl text-xs font-semibold bg-slate-900 dark:bg-emerald-700 text-white hover:opacity-90 transition cursor-pointer"
          >
            {kioskMode.value ? t('exitKiosk') : t('kioskMode')}
          </button>
        </div>
      </div>

      {!kioskMode.value && cameras.length > 1 && !expandedCamId && (
        <CameraFilterBar
          query={camQuery}
          onQuery={setCamQuery}
          statusFilter={statusFilter}
          onStatusFilter={setStatusFilter}
          total={cameras.length}
          shown={filteredCameras.length}
        />
      )}

      {loadError && cameras.length === 0 ? (
        <div
          role="alert"
          class="p-6 rounded-2xl border border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-200 text-center space-y-3"
        >
          <div class="text-xs font-semibold">{loadError}</div>
          <button
            type="button"
            onClick={loadCameras}
            class="h-9 px-4 rounded-xl text-xs font-semibold bg-rose-600 text-white hover:bg-rose-700 cursor-pointer"
          >
            {t('retryBtn')}
          </button>
        </div>
      ) : loading ? (
        <div class="p-8 text-center text-sm text-slate-500 dark:text-slate-400">
          {t('connectingStream')}
        </div>
      ) : cameras.length === 0 ? (
        <div class="p-8 sm:p-10 rounded-2xl border border-dashed border-slate-300 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] text-center space-y-3">
          <div class="w-11 h-11 mx-auto rounded-2xl bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 flex items-center justify-center">
            <Video class="w-5 h-5" />
          </div>
          <div class="space-y-1 max-w-md mx-auto">
            <h2 class="text-sm font-bold text-slate-900 dark:text-white">
              {canManage ? t('noCameras') : t('cameraNoLiveAccess')}
            </h2>
            {canManage && (
              <p class="text-xs text-slate-500 dark:text-slate-400">
                {t('addFirstCameraDesc')}
              </p>
            )}
          </div>
          {canManage && (
            <div class="pt-1">
              <button
                type="button"
                onClick={() => navigate('/cameras?add=1')}
                class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 transition cursor-pointer"
              >
                <Plus class="w-4 h-4" />
                <span>{t('addFirstCameraBtn')}</span>
              </button>
            </div>
          )}
        </div>
      ) : visibleCameras.length === 0 ? (
        <div class="p-8 rounded-2xl border border-dashed border-slate-300 dark:border-emerald-950/60 text-center text-sm text-slate-500 dark:text-slate-400 space-y-3">
          <div>{expandedCamId ? t('cameraNoLiveAccess') : t('noMatchingCameras')}</div>
          {!expandedCamId && (
            <button
              type="button"
              onClick={() => {
                setCamQuery('');
                setStatusFilter('all');
              }}
              class="h-9 px-4 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 cursor-pointer"
            >
              {t('clearFiltersBtn')}
            </button>
          )}
        </div>
      ) : (
        <MultiCamGrid
          cameras={visibleCameras}
          layout={activeLayout}
          focusedCamId={focusedCamId}
          onSelectFocus={(id) => setFocusedCamId(id)}
          globalStream={globalStream}
          streamSeq={streamSeq}
          transportMode={whepAvailable ? transportMode : 'mse'}
          whepFallbackMap={whepFallbackMap}
          onWhepFallback={(camId, msg) => {
            setWhepFallbackMap((prev) => ({ ...prev, [camId]: true }));
            if (msg) pushToast(msg, 'info');
          }}
          unmutedCamId={unmutedCamId}
          onToggleMuteCam={(id) =>
            setUnmutedCamId((cur) => (cur === id ? null : id))
          }
          onExpandCam={(id) => {
            setExpandedCamId((cur) => {
              const next = cur === id ? null : id;
              replaceRouteQuery({ cam: next });
              return next;
            });
          }}
          onOpenPtz={
            canManage
              ? (cam) => setPtzCam((cur) => (cur?.id === cam.id ? null : cam))
              : undefined
          }
        />
      )}

      {ptzCam && canManage && (
        <PtzJoystickPad camera={ptzCam} onClose={() => setPtzCam(null)} />
      )}
    </div>
  );
}
