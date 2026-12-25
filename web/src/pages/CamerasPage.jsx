import { HelpHint } from '../components/HelpHint.jsx';
import { useEffect, useState } from 'preact/hooks';
import {
  CalendarClock,
  ChevronDown,
  ChevronUp,
  Clock,
  Copy,
  Crosshair,
  History,
  Link2,
  Play,
  Plus,
  Settings2,
  Trash2,
  Video,
} from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { copyTextToClipboard } from '../utils/clipboard.js';
import { formatBitrate, formatDateTimeMs } from '../utils/formatters.js';
import { createSingleFlight, startVisibilityAwareInterval } from '../utils/pollingScheduler.js';
import { navigate, replaceRouteQuery, routeQuery } from '../utils/router.js';
import {
  authUser,
  camerasList,
  lastCameraStatusEvent,
  locale,
  pushToast,
  t,
} from '../state/appStore.js';
import { StatusBadge } from '../components/StatusBadge.jsx';
import { CameraFilterBar, cameraMatchesFilter, sharedCameraFilter } from '../components/CameraFilterBar.jsx';
import { LazyView } from '../components/LazyView.jsx';
import { ConfirmActionModal } from '../components/ConfirmActionModal.jsx';

const loadCameraOnboardingWizard = () => import('../components/CameraOnboardingWizard.jsx');
const loadCameraEditModal = () => import('../components/CameraEditModal.jsx');
const loadScheduleGridEditor = () => import('../components/ScheduleGridEditor.jsx');
const loadZonePolygonEditor = () => import('../components/ZonePolygonEditor.jsx');

export function CamerasPage() {
  const [volumes, setVolumes] = useState([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [showWizard, setShowWizard] = useState(false);
  const [editCam, setEditCam] = useState(null);
  const [scheduleCam, setScheduleCam] = useState(null);
  const [zonesCam, setZonesCam] = useState(null);
  const [confirmDeleteCam, setConfirmDeleteCam] = useState(null);
  const [deletingCam, setDeletingCam] = useState(false);
  const [expandedUrls, setExpandedUrls] = useState({});
  const [camQuery, setCamQueryState] = useState(sharedCameraFilter.query);
  const [statusFilter, setStatusFilterState] = useState(sharedCameraFilter.status);
  const setCamQuery = (v) => { sharedCameraFilter.query = v; setCamQueryState(v); };
  const setStatusFilter = (v) => { sharedCameraFilter.status = v; setStatusFilterState(v); };

  const canManage = ['admin', 'operator'].includes(authUser.value?.user?.role);
  const cameras = camerasList.value;

  const loadData = async () => {
    setLoading(true);
    setLoadError('');
    try {
      const [cams, vols] = await Promise.all([
        apiRequest('/api/v1/cameras'),
        apiRequest('/api/v1/storage/volumes'),
      ]);
      camerasList.value = cams || [];
      setVolumes(vols || []);
    } catch (err) {
      setLoadError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadData();
  }, []);

  useEffect(() => {
    if (routeQuery.value?.add === '1' && canManage) {
      setShowWizard(true);
      replaceRouteQuery({ add: null });
    }
  }, [routeQuery.value?.add, canManage]);

  useEffect(() => {
    const hasConnecting = cameras.some(
      (cam) => (cam.runtime?.status || cam.status) === 'connecting',
    );
    if (!hasConnecting) return undefined;
    const pollConnecting = createSingleFlight(async () => {
      try {
        const cams = await apiRequest('/api/v1/cameras');
        if (Array.isArray(cams)) camerasList.value = cams;
      } catch {
        // non-fatal during connecting poll
      }
    });
    return startVisibilityAwareInterval(pollConnecting, 2500, {
      runImmediately: false,
      refreshOnVisible: true,
    });
  }, [cameras.map((c) => `${c.id}:${c.status}`).join(','), lastCameraStatusEvent.value?.received_at_ms]);

  const handleCopyUrl = async (url) => {
    if (!url) return;
    try {
      await copyTextToClipboard(url);
      pushToast(t.value('copiedToast'), 'info');
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const toggleStreamUrls = (camId) => {
    setExpandedUrls((prev) => ({ ...prev, [camId]: !prev[camId] }));
  };

  const handleSyncTime = async (camId) => {
    try {
      await apiRequest(`/api/v1/cameras/${camId}/sync-time`, { method: 'POST' });
      pushToast(t.value('timeSyncedToast'), 'info');
      await loadData();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleSaveSchedule = async (camId, recordMode, scheduleJson) => {
    try {
      await apiRequest(`/api/v1/cameras/${camId}/schedule`, {
        method: 'PUT',
        body: { record_mode: recordMode, record_schedule_json: scheduleJson },
      });
      setScheduleCam(null);
      pushToast(t.value('scheduleSavedToast'), 'info');
      await loadData();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleDelete = async (camId) => {
    setDeletingCam(true);
    try {
      await apiRequest(`/api/v1/cameras/${camId}`, { method: 'DELETE' });
      setConfirmDeleteCam(null);
      pushToast(t.value('cameraDeletedToast'), 'info');
      await loadData();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setDeletingCam(false);
    }
  };

  return (
    <div class="space-y-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white flex items-center gap-2">
            {t.value('camerasTitle')} <HelpHint titleKey="helpCamerasTitle" bodyKey="helpCamerasBody" />
          </h1>
          <p class="text-xs text-slate-500 dark:text-slate-400">{t.value('camerasSubtitle')}</p>
        </div>
        {canManage && (
          <button
            type="button"
            onClick={() => setShowWizard(true)}
            class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 cursor-pointer"
          >
            <Plus class="w-4 h-4" />
            <span>{t.value('addCameraWizard')}</span>
          </button>
        )}
      </div>

      {loadError && (
        <div
          role="alert"
          class="p-4 rounded-2xl border border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-200 flex flex-wrap items-center justify-between gap-2 text-xs font-medium"
        >
          <span>{loadError}</span>
          <button
            type="button"
            onClick={loadData}
            class="h-8 px-3 rounded-lg bg-rose-600 text-white font-semibold hover:bg-rose-700 cursor-pointer"
          >
            {t.value('retryBtn')}
          </button>
        </div>
      )}

      {loading && cameras.length === 0 ? (
        <div class="p-8 text-center text-sm text-slate-500">{t.value('loadingLabel')}</div>
      ) : cameras.length === 0 ? (
        <div class="p-8 sm:p-10 rounded-2xl border border-dashed border-slate-300 dark:border-slate-700 bg-white dark:bg-[#111a15] text-center space-y-3">
          <div class="w-11 h-11 mx-auto rounded-2xl bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 flex items-center justify-center">
            <Video class="w-5 h-5" />
          </div>
          <div class="space-y-1 max-w-md mx-auto">
            <h2 class="text-sm font-bold text-slate-900 dark:text-white">{t.value('noCameras')}</h2>
            {canManage && (
              <p class="text-xs text-slate-500 dark:text-slate-400">
                {t.value('addFirstCameraDesc')}
              </p>
            )}
          </div>
          {canManage && (
            <div class="pt-1">
              <button
                type="button"
                onClick={() => setShowWizard(true)}
                class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 cursor-pointer"
              >
                <Plus class="w-4 h-4" />
                <span>{t.value('addFirstCameraBtn')}</span>
              </button>
            </div>
          )}
        </div>
      ) : (
        <>
        {cameras.length > 1 && (
          <CameraFilterBar
            query={camQuery}
            onQuery={setCamQuery}
            statusFilter={statusFilter}
            onStatusFilter={setStatusFilter}
            total={cameras.length}
            shown={cameras.filter((c) => cameraMatchesFilter(c, camQuery, statusFilter)).length}
          />
        )}
        {cameras.filter((c) => cameraMatchesFilter(c, camQuery, statusFilter)).length === 0 ? (
          <div class="p-8 rounded-2xl border border-dashed border-slate-300 dark:border-slate-700 text-center text-sm text-slate-500 dark:text-slate-400 space-y-3">
            <div>{t.value('noMatchingCameras')}</div>
            <button
              type="button"
              onClick={() => { setCamQuery(''); setStatusFilter('all'); }}
              class="h-9 px-4 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 cursor-pointer"
            >
              {t.value('clearFiltersBtn')}
            </button>
          </div>
        ) : (
        <div class="grid grid-cols-1 lg:grid-cols-2 gap-4">
          {cameras.filter((c) => cameraMatchesFilter(c, camQuery, statusFilter)).map((cam) => {
            const urlsOpen = Boolean(expandedUrls[cam.id]);
            const supportsOnvifTime = Boolean(cam.onvif_xaddr || cam.sync_time_onvif);
            return (
              <div
                key={cam.id}
                class="p-4 sm:p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-3 min-w-0 shadow-sm hover:shadow-md hover:border-emerald-500/40 transition"
              >
                <div class="flex items-start justify-between gap-2">
                  <div class="min-w-0">
                    <div class="flex items-center gap-2 flex-wrap">
                      <h3 class="font-bold text-sm text-slate-900 dark:text-white truncate">
                        {cam.name}
                      </h3>
                      <StatusBadge status={cam.status} />
                    </div>
                    <div class="text-xs text-slate-500 mt-0.5 break-all">
                      {cam.ip_address} • {cam.brand} {cam.model} • {cam.ingest_engine}
                      {cam.runtime?.video_codec ? ` • ${cam.runtime.video_codec}` : ''}
                      {cam.runtime?.width ? ` ${cam.runtime.width}x${cam.runtime.height}` : ''}
                      {cam.runtime?.bitrate_bps ? ` • ${formatBitrate(cam.runtime.bitrate_bps)}` : ''}
                    </div>
                  </div>
                </div>

                <div class="text-xs text-slate-600 dark:text-slate-400 space-y-2 bg-slate-50 dark:bg-white/[0.02] p-3 rounded-xl">
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <div class="break-words min-w-0">
                      <strong>{t.value('recordMode')}:</strong>{' '}
                      {cam.record_mode === 'always'
                        ? t.value('modeAlways')
                        : cam.record_mode === 'events_only'
                          ? t.value('modeEvents')
                          : t.value('modeDisabled')}{' '}
                      (
                      {cam.record_stream === 'sub'
                        ? t.value('streamSubSd')
                        : t.value('streamMainHd')}
                      ) |{' '}
                      <strong>
                        {cam.onvif_events_enabled
                          ? t.value('onvifEventsOn')
                          : t.value('onvifEventsOff')}
                      </strong>
                      {supportsOnvifTime && (
                        <>
                          {' '}
                          | <strong>ONVIF UTC:</strong>{' '}
                          {cam.sync_time_onvif
                            ? formatDateTimeMs(cam.last_time_sync_at, locale.value)
                            : t.value('statusDisabledLabel')}
                        </>
                      )}
                    </div>
                    <button
                      type="button"
                      aria-expanded={urlsOpen}
                      onClick={() => toggleStreamUrls(cam.id)}
                      class="inline-flex items-center gap-1 text-[11px] font-semibold text-brand-600 dark:text-brand-400 hover:underline shrink-0 cursor-pointer"
                    >
                      <Link2 class="w-3.5 h-3.5" />
                      <span>
                        {urlsOpen ? t.value('hideStreamUrlsBtn') : t.value('showStreamUrlsBtn')}
                      </span>
                      {urlsOpen ? (
                        <ChevronUp class="w-3.5 h-3.5" />
                      ) : (
                        <ChevronDown class="w-3.5 h-3.5" />
                      )}
                    </button>
                  </div>

                  {urlsOpen && (
                    <div class="pt-2 border-t border-slate-200 dark:border-slate-800 space-y-1.5">
                      <div class="flex items-start justify-between gap-2 min-w-0">
                        <div class="min-w-0 break-all font-mono text-[11px]">
                          <strong class="font-sans">{t.value('mainStreamShort')}:</strong>{' '}
                          {cam.main_rtsp_url}
                        </div>
                        <button
                          type="button"
                          onClick={() => handleCopyUrl(cam.main_rtsp_url)}
                          class="h-7 inline-flex items-center gap-1 px-2 rounded-lg text-[11px] font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-200/60 dark:hover:bg-white/10 shrink-0 cursor-pointer"
                        >
                          <Copy class="w-3 h-3" />
                          <span>{t.value('copyStreamUrlBtn')}</span>
                        </button>
                      </div>
                      {cam.sub_rtsp_url && (
                        <div class="flex items-start justify-between gap-2 min-w-0">
                          <div class="min-w-0 break-all font-mono text-[11px]">
                            <strong class="font-sans">{t.value('subStreamShort')}:</strong>{' '}
                            {cam.sub_rtsp_url}
                          </div>
                          <button
                            type="button"
                            onClick={() => handleCopyUrl(cam.sub_rtsp_url)}
                            class="h-7 inline-flex items-center gap-1 px-2 rounded-lg text-[11px] font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-200/60 dark:hover:bg-white/10 shrink-0 cursor-pointer"
                          >
                            <Copy class="w-3 h-3" />
                            <span>{t.value('copyStreamUrlBtn')}</span>
                          </button>
                        </div>
                      )}
                    </div>
                  )}
                </div>

                <div class="flex flex-wrap items-center gap-2 pt-2.5 border-t border-slate-100 dark:border-emerald-950/50">
                  <button
                    type="button"
                    onClick={() => navigate(`/live?cam=${cam.id}`)}
                    class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 cursor-pointer"
                  >
                    <Play class="w-3.5 h-3.5" />
                    <span>{t.value('watchLiveBtn')}</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => navigate(`/timeline?cam=${cam.id}`)}
                    class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-semibold border border-emerald-600/50 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 cursor-pointer"
                  >
                    <History class="w-3.5 h-3.5" />
                    <span>{t.value('watchPlaybackBtn')}</span>
                  </button>

                  {canManage && (
                    <>
                      {supportsOnvifTime && (
                        <button
                          type="button"
                          onClick={() => handleSyncTime(cam.id)}
                          class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                        >
                          <Clock class="w-3.5 h-3.5" />
                          <span>{t.value('syncTimeNow')}</span>
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => setScheduleCam(cam)}
                        class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                      >
                        <CalendarClock class="w-3.5 h-3.5" />
                        <span>{t.value('editSchedule')}</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => setEditCam(cam)}
                        class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                      >
                        <Settings2 class="w-3.5 h-3.5" />
                        <span>{t.value('editCameraBtn')}</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => setZonesCam(cam)}
                        class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                      >
                        <Crosshair class="w-3.5 h-3.5" />
                        <span>{t.value('zonesBtn')}</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => setConfirmDeleteCam(cam)}
                        class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-medium text-rose-600 dark:text-rose-400 hover:bg-rose-500/10 sm:ml-auto cursor-pointer"
                      >
                        <Trash2 class="w-3.5 h-3.5" />
                        <span>{t.value('deleteBtn')}</span>
                      </button>
                    </>
                  )}
                </div>
              </div>
            );
          })}
        </div>
        )}
        </>
      )}

      {showWizard && (
        <LazyView
          loader={loadCameraOnboardingWizard}
          exportName="CameraOnboardingWizard"
          fallback={null}
          componentProps={{
            volumes,
            onClose: () => setShowWizard(false),
            onCreated: () => {
              setShowWizard(false);
              loadData();
            },
          }}
        />
      )}

      {editCam && (
        <LazyView
          loader={loadCameraEditModal}
          exportName="CameraEditModal"
          fallback={null}
          componentProps={{
            camera: editCam,
            volumes,
            onClose: () => setEditCam(null),
            onSaved: () => {
              setEditCam(null);
              loadData();
            },
          }}
        />
      )}

      {scheduleCam && (
        <LazyView
          loader={loadScheduleGridEditor}
          exportName="ScheduleGridEditor"
          fallback={null}
          componentProps={{
            camera: scheduleCam,
            onSave: handleSaveSchedule,
            onClose: () => setScheduleCam(null),
          }}
        />
      )}

      {zonesCam && (
        <LazyView
          loader={loadZonePolygonEditor}
          exportName="ZonePolygonEditor"
          fallback={null}
          componentProps={{
            camera: zonesCam,
            onClose: () => setZonesCam(null),
          }}
        />
      )}

      <ConfirmActionModal
        open={Boolean(confirmDeleteCam)}
        title={t.value('confirmDeleteCameraTitle')}
        message={t.value('confirmDeleteCameraMsg')}
        itemLabel={
          confirmDeleteCam ? `${confirmDeleteCam.name} (${confirmDeleteCam.ip_address})` : ''
        }
        confirmLabel={t.value('deleteBtn')}
        cancelLabel={t.value('cancel')}
        tone="danger"
        busy={deletingCam}
        onCancel={() => setConfirmDeleteCam(null)}
        onConfirm={() => confirmDeleteCam && handleDelete(confirmDeleteCam.id)}
      />
    </div>
  );
}
