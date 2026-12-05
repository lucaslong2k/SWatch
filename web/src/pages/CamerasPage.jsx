import { useEffect, useState } from 'preact/hooks';
import { Plus, Clock, CalendarClock, Trash2, Settings2, Crosshair } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { formatBitrate, formatDateTimeMs } from '../utils/formatters.js';
import { createSingleFlight, startVisibilityAwareInterval } from '../utils/pollingScheduler.js';
import {
  authUser,
  camerasList,
  lastCameraStatusEvent,
  locale,
  pushToast,
  t,
} from '../state/appStore.js';
import { StatusBadge } from '../components/StatusBadge.jsx';
import { CameraOnboardingWizard } from '../components/CameraOnboardingWizard.jsx';
import { CameraEditModal } from '../components/CameraEditModal.jsx';
import { ScheduleGridEditor } from '../components/ScheduleGridEditor.jsx';
import { ZonePolygonEditor } from '../components/ZonePolygonEditor.jsx';

export function CamerasPage() {
  const [volumes, setVolumes] = useState([]);
  const [showWizard, setShowWizard] = useState(false);
  const [editCam, setEditCam] = useState(null);
  const [scheduleCam, setScheduleCam] = useState(null);
  const [zonesCam, setZonesCam] = useState(null);
  const [confirmDeleteCam, setConfirmDeleteCam] = useState(null);

  const canManage = ['admin', 'operator'].includes(authUser.value?.user?.role);
  const cameras = camerasList.value;

  const loadData = async () => {
    try {
      const [cams, vols] = await Promise.all([
        apiRequest('/api/v1/cameras'),
        apiRequest('/api/v1/storage/volumes'),
      ]);
      camerasList.value = cams || [];
      setVolumes(vols || []);
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  useEffect(() => {
    loadData();
  }, []);

  useEffect(() => {
    const hasConnecting = cameras.some(
      (cam) => (cam.runtime?.status || cam.status) === 'connecting'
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

  const handleSyncTime = async (camId) => {
    try {
      await apiRequest(`/api/v1/cameras/${camId}/sync-time`, { method: 'POST' });
      pushToast('ONVIF UTC synced', 'info');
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
      pushToast('OK', 'info');
      await loadData();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleDelete = async (camId) => {
    try {
      await apiRequest(`/api/v1/cameras/${camId}`, { method: 'DELETE' });
      setConfirmDeleteCam(null);
      pushToast('OK', 'info');
      await loadData();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  return (
    <div class="space-y-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 class="text-xl font-bold text-slate-900 dark:text-white">{t.value('camerasTitle')}</h1>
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

      {cameras.length === 0 ? (
        <div class="p-8 rounded-2xl border border-dashed border-slate-300 dark:border-slate-700 text-center text-sm text-slate-500">
          {t.value('noCameras')}
        </div>
      ) : (
        <div class="grid grid-cols-1 lg:grid-cols-2 gap-4">
          {cameras.map((cam) => (
            <div
              key={cam.id}
              class="p-4 sm:p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-3 min-w-0"
            >
              <div class="flex items-start justify-between gap-2">
                <div class="min-w-0">
                  <div class="flex items-center gap-2 flex-wrap">
                    <h3 class="font-bold text-sm text-slate-900 dark:text-white truncate">{cam.name}</h3>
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

              <div class="text-xs text-slate-600 dark:text-slate-400 space-y-1 break-all bg-slate-50 dark:bg-white/[0.02] p-3 rounded-xl">
                <div><strong>Main:</strong> {cam.main_rtsp_url}</div>
                {cam.sub_rtsp_url && <div><strong>Sub:</strong> {cam.sub_rtsp_url}</div>}
                <div>
                  <strong>Mode:</strong> {cam.record_mode} (
                  {cam.record_stream === 'sub' ? t.value('streamSubSd') : t.value('streamMainHd')}) |{' '}
                  <strong>{cam.onvif_events_enabled ? t.value('onvifEventsOn') : t.value('onvifEventsOff')}</strong> |{' '}
                  <strong>ONVIF Time Sync:</strong>{' '}
                  {cam.sync_time_onvif ? formatDateTimeMs(cam.last_time_sync_at, locale.value) : 'Off'}
                </div>
              </div>

              {canManage && (
                <div class="flex flex-wrap items-center gap-2 pt-2.5 border-t border-slate-100 dark:border-emerald-950/50">
                  <button
                    type="button"
                    onClick={() => handleSyncTime(cam.id)}
                    class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                  >
                    <Clock class="w-3.5 h-3.5" />
                    <span>{t.value('syncTimeNow')}</span>
                  </button>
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
                    <span>{t.value('deleteCam')}</span>
                  </button>
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {showWizard && (
        <CameraOnboardingWizard
          volumes={volumes}
          onClose={() => setShowWizard(false)}
          onCreated={() => {
            setShowWizard(false);
            loadData();
          }}
        />
      )}

      {editCam && (
        <CameraEditModal
          camera={editCam}
          volumes={volumes}
          onClose={() => setEditCam(null)}
          onSaved={() => {
            setEditCam(null);
            loadData();
          }}
        />
      )}

      {scheduleCam && (
        <ScheduleGridEditor
          camera={scheduleCam}
          onSave={handleSaveSchedule}
          onClose={() => setScheduleCam(null)}
        />
      )}

      {zonesCam && (
        <ZonePolygonEditor
          camera={zonesCam}
          onClose={() => setZonesCam(null)}
        />
      )}

      {confirmDeleteCam && (
        <div class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm">
          <div class="w-full max-w-md rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl p-5 space-y-4">
            <h3 class="font-bold text-base text-slate-900 dark:text-white">
              {t.value('confirmDeleteCameraTitle')}
            </h3>
            <p class="text-xs text-slate-600 dark:text-slate-300 break-words">
              {t.value('confirmDeleteCameraMsg')}{' '}
              <strong class="text-slate-900 dark:text-white">
                {confirmDeleteCam.name} ({confirmDeleteCam.ip_address})
              </strong>
            </p>
            <div class="flex flex-wrap justify-end gap-2 pt-2 border-t border-slate-200 dark:border-slate-800">
              <button
                type="button"
                onClick={() => setConfirmDeleteCam(null)}
                class="h-9 px-4 rounded-xl text-xs font-medium border border-slate-300 dark:border-slate-700 cursor-pointer"
              >
                {t.value('cancel')}
              </button>
              <button
                type="button"
                onClick={() => handleDelete(confirmDeleteCam.id)}
                class="h-9 px-4 rounded-xl text-xs font-semibold bg-rose-600 text-white hover:bg-rose-700 cursor-pointer"
              >
                {t.value('deleteCam')}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
