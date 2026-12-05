import { useState } from 'preact/hooks';
import { Save, X } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { pushToast, t } from '../state/appStore.js';
import { isValidRtspUrl } from '../utils/validators.js';

export function CameraEditModal({ camera, volumes, onSaved, onClose }) {
  const [name, setName] = useState(camera.name || '');
  const [username, setUsername] = useState(camera.username || '');
  const [password, setPassword] = useState('');
  const [mainRtspUrl, setMainRtspUrl] = useState(camera.main_rtsp_url || '');
  const [subRtspUrl, setSubRtspUrl] = useState(camera.sub_rtsp_url || '');
  const [snapshotUrl, setSnapshotUrl] = useState(camera.snapshot_url || '');
  const [eventsXaddr, setEventsXaddr] = useState(camera.events_xaddr || '');
  const [ptzXaddr, setPtzXaddr] = useState(camera.ptz_xaddr || '');
  const [hasPtz, setHasPtz] = useState(Boolean(camera.has_ptz));
  const [hasTwoWayAudio, setHasTwoWayAudio] = useState(Boolean(camera.has_two_way_audio));
  const [ingestEngine, setIngestEngine] = useState(camera.ingest_engine || 'retina');
  const [detectSource, setDetectSource] = useState(camera.detect_source || 'onvif');
  const [recordMode, setRecordMode] = useState(camera.record_mode || 'always');
  const [recordStream, setRecordStream] = useState(camera.record_stream || 'main');
  const [volumeId, setVolumeId] = useState(String(camera.storage_volume_id || volumes?.[0]?.id || ''));
  const [syncTimeOnvif, setSyncTimeOnvif] = useState(Boolean(camera.sync_time_onvif));
  const [onvifEventsEnabled, setOnvifEventsEnabled] = useState(Boolean(camera.onvif_events_enabled));
  const [testingEvents, setTestingEvents] = useState(false);
  const [eventsTestResult, setEventsTestResult] = useState(null);
  const [saving, setSaving] = useState(false);

  const handleTestOnvifEvents = async () => {
    setTestingEvents(true);
    setEventsTestResult(null);
    try {
      let res;
      if (password.trim() || (eventsXaddr.trim() && eventsXaddr.trim() !== (camera.events_xaddr || ''))) {
        res = await apiRequest('/api/v1/discovery/test-onvif-events', {
          method: 'POST',
          body: {
            ip: camera.ip_address,
            onvif_port: camera.onvif_port || 80,
            events_xaddr: eventsXaddr.trim() || null,
            username,
            password,
          },
        });
      } else {
        res = await apiRequest(`/api/v1/cameras/${camera.id}/test-onvif-events`, {
          method: 'POST',
        });
      }
      setEventsTestResult(res);
    } catch (err) {
      setEventsTestResult({ supported: false, message: err.message });
    } finally {
      setTestingEvents(false);
    }
  };

  const handleSubmit = async (e) => {
    e.preventDefault();
    if (!isValidRtspUrl(mainRtspUrl)) {
      pushToast('Main RTSP URL không hợp lệ', 'error');
      return;
    }
    if (!subRtspUrl.trim() && recordStream === 'sub') {
      pushToast(t.value('recordStreamSubDisabledHint'), 'error');
      return;
    }
    setSaving(true);
    try {
      const payload = {
        name: name.trim() || camera.name,
        username,
        main_rtsp_url: mainRtspUrl.trim(),
        sub_rtsp_url: subRtspUrl.trim(),
        snapshot_url: snapshotUrl.trim(),
        events_xaddr: eventsXaddr.trim(),
        ptz_xaddr: ptzXaddr.trim(),
        has_ptz: hasPtz,
        has_two_way_audio: hasTwoWayAudio,
        ingest_engine: ingestEngine,
        detect_source: detectSource,
        record_mode: recordMode,
        record_stream: subRtspUrl.trim() ? recordStream : 'main',
        storage_volume_id: volumeId ? Number(volumeId) : camera.storage_volume_id,
        sync_time_onvif: syncTimeOnvif,
        onvif_events_enabled: onvifEventsEnabled,
      };
      if (password.trim()) {
        payload.password = password;
      }
      await apiRequest(`/api/v1/cameras/${camera.id}`, {
        method: 'PUT',
        body: payload,
      });
      pushToast('OK', 'info');
      onSaved();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm">
      <div class="w-full max-w-xl max-h-[90dvh] flex flex-col rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden">
        <div class="flex items-center justify-between px-5 py-4 border-b border-slate-200 dark:border-slate-800 shrink-0">
          <h3 class="font-bold text-base text-slate-900 dark:text-white truncate">
            {t.value('editCameraTitle')} — {camera.name}
          </h3>
          <button type="button" onClick={onClose} class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10">
            <X class="w-4 h-4" />
          </button>
        </div>

        <form onSubmit={handleSubmit} class="p-5 overflow-y-auto space-y-3">
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <div>
              <label htmlFor="edit-cam-name" class="block text-xs font-medium mb-1 text-slate-500">{t.value('cameraName')}</label>
              <input
                id="edit-cam-name"
                name="name"
                type="text"
                value={name}
                onInput={(e) => setName(e.target.value)}
                required
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label htmlFor="edit-cam-record-mode" class="block text-xs font-medium mb-1 text-slate-500">{t.value('recordMode')}</label>
              <select
                id="edit-cam-record-mode"
                name="record_mode"
                value={recordMode}
                onChange={(e) => setRecordMode(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              >
                <option value="always">{t.value('modeAlways')}</option>
                <option value="events_only">{t.value('modeEvents')}</option>
                <option value="disabled">{t.value('modeDisabled')}</option>
              </select>
            </div>
            <div>
              <label htmlFor="edit-cam-user" class="block text-xs font-medium mb-1 text-slate-500">{t.value('camUser')}</label>
              <input
                id="edit-cam-user"
                name="cam_username"
                autoComplete="off"
                type="text"
                value={username}
                onInput={(e) => setUsername(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label htmlFor="edit-cam-pass" class="block text-xs font-medium mb-1 text-slate-500">{t.value('camPass')}</label>
              <input
                id="edit-cam-pass"
                name="cam_password"
                autoComplete="new-password"
                type="password"
                value={password}
                onInput={(e) => setPassword(e.target.value)}
                placeholder="••••••"
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div class="sm:col-span-2">
              <label htmlFor="edit-cam-main-rtsp" class="block text-xs font-medium mb-1 text-slate-500">{t.value('mainStreamUrl')}</label>
              <input
                id="edit-cam-main-rtsp"
                name="main_rtsp_url"
                type="text"
                value={mainRtspUrl}
                onInput={(e) => setMainRtspUrl(e.target.value)}
                required
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div class="sm:col-span-2">
              <label htmlFor="edit-cam-sub-rtsp" class="block text-xs font-medium mb-1 text-slate-500">{t.value('subStreamUrl')}</label>
              <input
                id="edit-cam-sub-rtsp"
                name="sub_rtsp_url"
                type="text"
                value={subRtspUrl}
                onInput={(e) => {
                  const v = e.target.value;
                  setSubRtspUrl(v);
                  if (!v.trim() && recordStream === 'sub') {
                    setRecordStream('main');
                  }
                }}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label htmlFor="edit-cam-record-stream" class="block text-xs font-medium mb-1 text-slate-500">{t.value('recordStreamLabel')}</label>
              <select
                id="edit-cam-record-stream"
                name="record_stream"
                value={recordStream}
                onChange={(e) => setRecordStream(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              >
                <option value="main">{t.value('recordStreamMainHd')}</option>
                <option value="sub" disabled={!subRtspUrl.trim()}>
                  {t.value('recordStreamSubSd')}
                </option>
              </select>
              {!subRtspUrl.trim() && (
                <div class="text-[11px] text-amber-600 dark:text-amber-400 mt-1">
                  {t.value('recordStreamSubDisabledHint')}
                </div>
              )}
            </div>
            {volumes?.length > 0 && (
              <div>
                <label htmlFor="edit-cam-volume" class="block text-xs font-medium mb-1 text-slate-500">Storage Volume</label>
                <select
                  id="edit-cam-volume"
                  name="storage_volume_id"
                  value={volumeId}
                  onChange={(e) => setVolumeId(e.target.value)}
                  class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                >
                  {volumes.map((v) => (
                    <option key={v.id} value={v.id}>{v.name}</option>
                  ))}
                </select>
              </div>
            )}
            <div class="sm:col-span-2">
              <label htmlFor="edit-cam-events-xaddr" class="block text-xs font-medium mb-1 text-slate-500">{t.value('eventsXaddrLabel')}</label>
              <input
                id="edit-cam-events-xaddr"
                name="events_xaddr"
                type="text"
                value={eventsXaddr}
                onInput={(e) => setEventsXaddr(e.target.value)}
                placeholder="http://.../onvif/event_service"
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label htmlFor="edit-cam-detect-source" class="block text-xs font-medium mb-1 text-slate-500">{t.value('detectSourceLabel')}</label>
              <select
                id="edit-cam-detect-source"
                name="detect_source"
                value={detectSource}
                onChange={(e) => setDetectSource(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              >
                <option value="onvif">{t.value('detectOnvif')}</option>
                <option value="sub_keyframe">{t.value('detectLuma')}</option>
                <option value="both">{t.value('detectBoth')}</option>
                <option value="disabled">{t.value('detectDisabled')}</option>
              </select>
            </div>
            <div>
              <label htmlFor="edit-cam-snapshot-url" class="block text-xs font-medium mb-1 text-slate-500">{t.value('snapshotUrlLabel')}</label>
              <input
                id="edit-cam-snapshot-url"
                name="snapshot_url"
                type="text"
                value={snapshotUrl}
                onInput={(e) => setSnapshotUrl(e.target.value)}
                placeholder="http://.../onvif/snapshot"
                class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div class="sm:col-span-2 grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1">
              <div>
                <label htmlFor="edit-cam-ingest-engine" class="block text-xs font-medium mb-1 text-slate-500">{t.value('ingestEngineLabel')}</label>
                <select
                  id="edit-cam-ingest-engine"
                  name="ingest_engine"
                  value={ingestEngine}
                  onChange={(e) => setIngestEngine(e.target.value)}
                  class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                >
                  <option value="retina">{t.value('ingestRtspNative')}</option>
                  <option value="go2rtc">{t.value('ingestGo2Rtc')}</option>
                </select>
              </div>
              <div class="flex flex-col justify-end gap-2 pb-1">
                <label htmlFor="edit-cam-two-way" class="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-slate-300 cursor-pointer">
                  <input
                    id="edit-cam-two-way"
                    name="has_two_way_audio"
                    type="checkbox"
                    checked={hasTwoWayAudio}
                    onChange={(e) => setHasTwoWayAudio(e.target.checked)}
                  />
                  <span>{t.value('hasTwoWayAudioLabel')}</span>
                </label>
                <label htmlFor="edit-cam-ptz" class="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-slate-300 cursor-pointer">
                  <input
                    id="edit-cam-ptz"
                    name="has_ptz"
                    type="checkbox"
                    checked={hasPtz}
                    onChange={(e) => setHasPtz(e.target.checked)}
                  />
                  <span>{t.value('ptzEnabledLabel')}</span>
                </label>
              </div>
              {hasPtz && (
                <div class="sm:col-span-2">
                  <input
                    id="edit-cam-ptz-xaddr"
                    name="ptz_xaddr"
                    aria-label={t.value('ptzXaddrLabel')}
                    type="text"
                    value={ptzXaddr}
                    onInput={(e) => setPtzXaddr(e.target.value)}
                    placeholder="http://.../onvif/ptz_service"
                    class="w-full min-w-0 px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                  />
                </div>
              )}
            </div>
          </div>

          <label htmlFor="edit-cam-sync-time" class="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-slate-300">
            <input
              id="edit-cam-sync-time"
              name="sync_time_onvif"
              type="checkbox"
              checked={syncTimeOnvif}
              onChange={(e) => setSyncTimeOnvif(e.target.checked)}
              class="rounded"
            />
            <span>{t.value('syncOnvifTimeLabel')}</span>
          </label>

          <div class="p-3 rounded-xl border border-slate-200 dark:border-slate-800 bg-slate-50/70 dark:bg-white/[0.02] space-y-2">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <label htmlFor="edit-cam-onvif-events" class="flex items-center gap-2 text-xs font-semibold text-slate-800 dark:text-slate-200 cursor-pointer">
                <input
                  id="edit-cam-onvif-events"
                  name="onvif_events_enabled"
                  type="checkbox"
                  checked={onvifEventsEnabled}
                  onChange={(e) => setOnvifEventsEnabled(e.target.checked)}
                  class="rounded"
                />
                <span>{t.value('onvifEventsLabel')}</span>
              </label>
              <button
                type="button"
                onClick={handleTestOnvifEvents}
                disabled={testingEvents}
                class="px-3 py-1.5 rounded-lg text-xs font-semibold border border-emerald-600 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 disabled:opacity-50 cursor-pointer"
              >
                {testingEvents ? t.value('testingOnvifEvents') : t.value('testOnvifEventsBtn')}
              </button>
            </div>
            <div class="text-[11px] text-slate-500 dark:text-slate-400">
              {t.value('onvifEventsHint')}
            </div>
            {eventsTestResult && (
              <div
                class={`px-2.5 py-1.5 rounded-lg text-xs font-medium border ${
                  eventsTestResult.supported
                    ? 'bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 border-emerald-500/30'
                    : 'bg-rose-500/10 text-rose-700 dark:text-rose-300 border-rose-500/30'
                }`}
              >
                {eventsTestResult.supported ? '✓ ' : '⚠ '}
                {eventsTestResult.message}
              </div>
            )}
          </div>

          <div class="flex flex-wrap justify-end gap-2 pt-2 border-t border-slate-200 dark:border-slate-800">
            <button
              type="button"
              onClick={onClose}
              class="h-9 px-4 rounded-xl text-sm font-medium border border-slate-300 dark:border-slate-700 cursor-pointer"
            >
              {t.value('cancel')}
            </button>
            <button
              type="submit"
              disabled={saving}
              class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-sm font-semibold bg-brand-500 text-white hover:bg-brand-600 disabled:opacity-60 cursor-pointer"
            >
              <Save class="w-4 h-4" />
              <span>{t.value('saveCamera')}</span>
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
