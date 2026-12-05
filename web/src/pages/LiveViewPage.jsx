import { useEffect, useState } from 'preact/hooks';
import { MultiCamGrid } from '../components/MultiCamGrid.jsx';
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
import { replaceRouteQuery, routeQuery } from '../utils/router.js';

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
  const canUsePtz = ['admin', 'operator'].includes(authUser.value?.user?.role);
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
    });
  }, [layout, globalStream, focusedCamId, kioskMode.value]);

  useEffect(() => {
    let active = true;
    apiRequest('/api/v1/cameras')
      .then((res) => {
        if (active) camerasList.value = res?.items || res || [];
      })
      .catch((err) => {
        if (active) pushToast(err.message, 'error');
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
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
      if (e.key === 'Escape' && kioskMode.value) {
        kioskMode.value = false;
        if (document.fullscreenElement) {
          document.exitFullscreen().catch(() => {});
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const toggleKiosk = () => {
    const next = !kioskMode.value;
    kioskMode.value = next;
    if (next) {
      document.documentElement.requestFullscreen?.().catch(() => {});
    } else if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => {});
    }
  };

  const visibleCameras = expandedCamId
    ? cameras.filter((c) => c.id === expandedCamId)
    : cameras;
  const activeLayout = expandedCamId ? '1x1' : layout;

  return (
    <div class="space-y-4">
      <div class="flex flex-col md:flex-row md:items-center justify-between gap-3">
        {!kioskMode.value && (
          <div class="min-w-0">
            <h1 class="text-xl font-bold text-slate-900 dark:text-white truncate">
              {t('liveTitle')}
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
                onClick={() => {
                  setExpandedCamId(null);
                  replaceRouteQuery({ cam: null });
                  setLayout(grid);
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

          <div class="h-9 inline-flex items-center rounded-xl border border-slate-200 dark:border-emerald-950/60 overflow-hidden bg-white dark:bg-[#111a15] p-0.5">
            {[
              { id: 'mse', label: t('streamModeMse') },
              { id: 'whep', label: t('streamModeWhep') },
            ].map((tp) => {
              const isDisabled = tp.id === 'whep' && !whepAvailable;
              return (
                <button
                  key={tp.id}
                  type="button"
                  disabled={isDisabled}
                  aria-disabled={isDisabled}
                  title={isDisabled ? t('whepRequiresGo2rtcHint') : tp.label}
                  onClick={() => {
                    if (isDisabled) return;
                    setWhepFallbackMap({});
                    setTransportMode(tp.id);
                  }}
                  class={`h-full px-2.5 rounded-lg text-xs font-semibold transition ${
                    isDisabled
                      ? 'text-slate-400 dark:text-slate-500 opacity-50 cursor-not-allowed'
                      : transportMode === tp.id
                        ? 'bg-sky-600 text-white cursor-pointer'
                        : 'text-slate-600 dark:text-slate-300 cursor-pointer'
                  }`}
                >
                  {tp.label}
                </button>
              );
            })}
          </div>

          <button
            type="button"
            onClick={toggleKiosk}
            class="h-9 px-3 rounded-xl text-xs font-semibold bg-slate-900 dark:bg-emerald-700 text-white hover:opacity-90 transition cursor-pointer"
          >
            {kioskMode.value ? t('exitKiosk') : t('kioskMode')}
          </button>
        </div>
      </div>

      {!whepAvailable && !kioskMode.value && (
        <div class="text-[11px] text-slate-500 dark:text-slate-400">
          {t('whepRequiresGo2rtcHint')}
        </div>
      )}

      {loading ? (
        <div class="p-8 text-center text-sm text-slate-500 dark:text-slate-400">
          {t('connectingStream')}
        </div>
      ) : visibleCameras.length === 0 ? (
        <div class="p-8 rounded-2xl border border-dashed border-slate-300 dark:border-emerald-950/60 text-center text-sm text-slate-500 dark:text-slate-400">
          {t('cameraNoLiveAccess')}
        </div>
      ) : (
        <MultiCamGrid
          cameras={visibleCameras}
          layout={activeLayout}
          focusedCamId={focusedCamId}
          onSelectFocus={(id) => setFocusedCamId(id)}
          globalStream={globalStream}
          streamSeq={streamSeq}
          transportMode={transportMode}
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
            canUsePtz
              ? (cam) => setPtzCam((cur) => (cur?.id === cam.id ? null : cam))
              : undefined
          }
        />
      )}

      {ptzCam && canUsePtz && (
        <PtzJoystickPad camera={ptzCam} onClose={() => setPtzCam(null)} />
      )}
    </div>
  );
}
