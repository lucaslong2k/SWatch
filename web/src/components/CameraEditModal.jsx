import { useEffect, useState } from 'preact/hooks';
import { ChevronDown, ChevronUp, Save, SearchCheck, Settings2, X } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { overviewData, pushToast, refreshOverview, t } from '../state/appStore.js';
import { isValidIpOrHost, isValidRtspUrl } from '../utils/validators.js';

export function CameraEditModal({ camera, volumes, onSaved, onClose }) {
  // Top-layer essential fields
  const [name, setName] = useState(camera.name || '');
  const [recordMode, setRecordMode] = useState(camera.record_mode || 'always');
  const [username, setUsername] = useState(camera.username || '');
  const [password, setPassword] = useState('');
  const [volumeId, setVolumeId] = useState(
    String(camera.storage_volume_id || volumes?.[0]?.id || ''),
  );

  // Collapsible Advanced fields (collapsed by default)
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [ipAddress, setIpAddress] = useState(camera.ip_address || '');
  const [onvifPort, setOnvifPort] = useState(camera.onvif_port ? String(camera.onvif_port) : '');
  const [rtspPort, setRtspPort] = useState(camera.rtsp_port ? String(camera.rtsp_port) : '554');
  const [brand, setBrand] = useState(camera.brand || '');
  const [model, setModel] = useState(camera.model || '');
  const [mainRtspUrl, setMainRtspUrl] = useState(camera.main_rtsp_url || '');
  const [subRtspUrl, setSubRtspUrl] = useState(camera.sub_rtsp_url || '');
  const [snapshotUrl, setSnapshotUrl] = useState(camera.snapshot_url || '');
  const [onvifXaddr, setOnvifXaddr] = useState(camera.onvif_xaddr || '');
  const [eventsXaddr, setEventsXaddr] = useState(camera.events_xaddr || '');
  const [ptzXaddr, setPtzXaddr] = useState(camera.ptz_xaddr || '');
  const [hasPtz, setHasPtz] = useState(Boolean(camera.has_ptz));
  const [hasAudio, setHasAudio] = useState(Boolean(camera.has_audio));
  const [hasTwoWayAudio, setHasTwoWayAudio] = useState(Boolean(camera.has_two_way_audio));
  const [ingestEngine, setIngestEngine] = useState(camera.ingest_engine || 'retina');
  const [detectSource, setDetectSource] = useState(camera.detect_source || 'onvif');
  const [recordStream, setRecordStream] = useState(camera.record_stream || 'main');
  const [syncTimeOnvif, setSyncTimeOnvif] = useState(Boolean(camera.sync_time_onvif));
  const [onvifEventsEnabled, setOnvifEventsEnabled] = useState(
    Boolean(camera.onvif_events_enabled),
  );

  const [probing, setProbing] = useState(false);
  const [testingEvents, setTestingEvents] = useState(false);
  const [eventsTestResult, setEventsTestResult] = useState(null);
  const [saving, setSaving] = useState(false);

  const showGo2rtcOption =
    Boolean(overviewData.value?.go2rtc_whep_available) || ingestEngine === 'go2rtc';
  const showFfmpegOption =
    Boolean(overviewData.value?.ffmpeg_available) || ingestEngine === 'ffmpeg_fallback';

  useEffect(() => {
    if (!overviewData.value) {
      refreshOverview();
    }
  }, []);

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === 'Escape' && !saving && !probing) {
        onClose?.();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [saving, probing, onClose]);

  const handleAutoReprobe = async () => {
    if (!isValidIpOrHost(ipAddress)) {
      pushToast(t.value('wizardInvalidIpHint'), 'error');
      return;
    }
    setProbing(true);
    try {
      const parsedOnvifPort = onvifPort.trim() ? Number(onvifPort) : null;
      const res = await apiRequest('/api/v1/discovery/probe', {
        method: 'POST',
        timeoutMs: 30_000,
        body: {
          ip: ipAddress.trim(),
          onvif_port:
            Number.isFinite(parsedOnvifPort) && parsedOnvifPort > 0 ? parsedOnvifPort : null,
          rtsp_port: Number(rtspPort) || 554,
          username,
          password,
          brand_hint: brand || undefined,
        },
      });
      if (res.main_rtsp_url) setMainRtspUrl(res.main_rtsp_url);
      if (res.sub_rtsp_url) setSubRtspUrl(res.sub_rtsp_url);
      if (res.snapshot_url) setSnapshotUrl(res.snapshot_url);
      if (res.onvif_xaddr) setOnvifXaddr(res.onvif_xaddr);
      if (res.ptz_xaddr) setPtzXaddr(res.ptz_xaddr);
      if (res.events_xaddr) setEventsXaddr(res.events_xaddr);
      if (res.brand) setBrand(res.brand);
      if (res.model) setModel(res.model);
      if (typeof res.has_ptz === 'boolean') setHasPtz(res.has_ptz);
      if (typeof res.has_audio === 'boolean') setHasAudio(res.has_audio);
      pushToast(t.value('reprobeSuccessToast'), 'info');
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setProbing(false);
    }
  };

  const handleTestOnvifEvents = async () => {
    setTestingEvents(true);
    setEventsTestResult(null);
    try {
      let res;
      const hostChanged = ipAddress.trim() !== (camera.ip_address || '');
      const portChanged = (Number(onvifPort) || 80) !== (camera.onvif_port || 80);
      if (
        password.trim() ||
        hostChanged ||
        portChanged ||
        (eventsXaddr.trim() && eventsXaddr.trim() !== (camera.events_xaddr || ''))
      ) {
        res = await apiRequest('/api/v1/discovery/test-onvif-events', {
          method: 'POST',
          timeoutMs: 30_000,
          body: {
            ip: ipAddress.trim() || camera.ip_address,
            onvif_port: Number(onvifPort) || camera.onvif_port || 80,
            events_xaddr: eventsXaddr.trim() || null,
            username,
            password,
          },
        });
      } else {
        res = await apiRequest(`/api/v1/cameras/${camera.id}/test-onvif-events`, {
          method: 'POST',
          timeoutMs: 30_000,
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
    if (!isValidIpOrHost(ipAddress)) {
      setShowAdvanced(true);
      pushToast(t.value('wizardInvalidIpHint'), 'error');
      return;
    }
    if (!isValidRtspUrl(mainRtspUrl)) {
      setShowAdvanced(true);
      pushToast(t.value('wizardInvalidRtspHint'), 'error');
      return;
    }
    if (!subRtspUrl.trim() && recordStream === 'sub') {
      setShowAdvanced(true);
      pushToast(t.value('recordStreamSubDisabledHint'), 'error');
      return;
    }
    setSaving(true);
    try {
      const parsedOnvif = Number(onvifPort);
      const parsedRtsp = Number(rtspPort);
      const payload = {
        name: name.trim() || camera.name,
        ip_address: ipAddress.trim(),
        onvif_port:
          Number.isInteger(parsedOnvif) && parsedOnvif >= 1 && parsedOnvif <= 65535
            ? parsedOnvif
            : camera.onvif_port || 80,
        rtsp_port:
          Number.isInteger(parsedRtsp) && parsedRtsp >= 1 && parsedRtsp <= 65535
            ? parsedRtsp
            : camera.rtsp_port || 554,
        brand: brand.trim() || camera.brand,
        model: model.trim(),
        username,
        main_rtsp_url: mainRtspUrl.trim(),
        sub_rtsp_url: subRtspUrl.trim(),
        snapshot_url: snapshotUrl.trim(),
        onvif_xaddr: onvifXaddr.trim(),
        events_xaddr: eventsXaddr.trim(),
        ptz_xaddr: ptzXaddr.trim(),
        has_ptz: hasPtz,
        has_audio: hasAudio,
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
      pushToast(t.value('cameraUpdatedToast'), 'info');
      onSaved();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div class="fixed inset-0 z-50 flex items-center justify-center p-3 sm:p-4 bg-black/60 backdrop-blur-sm">
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="edit-camera-modal-title"
        class="w-full max-w-xl max-h-[90dvh] flex flex-col rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden min-w-0"
      >
        <div class="flex items-center justify-between gap-2 px-5 py-4 border-b border-slate-200 dark:border-slate-800 shrink-0">
          <h3
            id="edit-camera-modal-title"
            class="font-bold text-base text-slate-900 dark:text-white truncate"
          >
            {t.value('editCameraTitle')} — {camera.name}
          </h3>
          <button
            type="button"
            onClick={onClose}
            aria-label={t.value('close')}
            class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 shrink-0 cursor-pointer"
          >
            <X class="w-4 h-4" />
          </button>
        </div>

        <form onSubmit={handleSubmit} class="p-4 sm:p-5 overflow-y-auto space-y-4 min-w-0">
          {/* Layer 1: 5 Essential Fields */}
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <div>
              <label htmlFor="edit-cam-name" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('cameraName')}
              </label>
              <input
                id="edit-cam-name"
                name="name"
                type="text"
                value={name}
                onInput={(e) => setName(e.target.value)}
                required
                class="w-full h-10 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label
                htmlFor="edit-cam-record-mode"
                class="block text-xs font-medium mb-1 text-slate-500"
              >
                {t.value('recordMode')}
              </label>
              <select
                id="edit-cam-record-mode"
                name="record_mode"
                value={recordMode}
                onChange={(e) => setRecordMode(e.target.value)}
                class="w-full h-10 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              >
                <option value="always">{t.value('modeAlways')}</option>
                <option value="events_only">{t.value('modeEvents')}</option>
                <option value="disabled">{t.value('modeDisabled')}</option>
              </select>
            </div>
            <div>
              <label htmlFor="edit-cam-user" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('camUser')}
              </label>
              <input
                id="edit-cam-user"
                name="cam_username"
                autoComplete="off"
                type="text"
                value={username}
                onInput={(e) => setUsername(e.target.value)}
                class="w-full h-10 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label htmlFor="edit-cam-pass" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('camPass')}
              </label>
              <input
                id="edit-cam-pass"
                name="cam_password"
                autoComplete="new-password"
                type="password"
                value={password}
                onInput={(e) => setPassword(e.target.value)}
                placeholder="••••••"
                class="w-full h-10 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            {volumes?.length > 0 && (
              <div class="sm:col-span-2">
                <label
                  htmlFor="edit-cam-volume"
                  class="block text-xs font-medium mb-1 text-slate-500"
                >
                  {t.value('storageVolumeLabel')}
                </label>
                <select
                  id="edit-cam-volume"
                  name="storage_volume_id"
                  value={volumeId}
                  onChange={(e) => setVolumeId(e.target.value)}
                  class="w-full h-10 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                >
                  {volumes.map((v) => (
                    <option key={v.id} value={v.id}>
                      {v.name}
                    </option>
                  ))}
                </select>
              </div>
            )}
          </div>

          {/* Layer 2: Collapsible Advanced Accordion */}
          <div class="rounded-xl border border-slate-200 dark:border-slate-800 overflow-hidden">
            <button
              type="button"
              aria-expanded={showAdvanced}
              aria-controls="edit-cam-advanced-panel"
              onClick={() => setShowAdvanced((v) => !v)}
              class="w-full flex items-center justify-between gap-2 px-3.5 py-2.5 text-left text-xs font-semibold text-slate-700 dark:text-slate-200 bg-slate-50/80 dark:bg-white/[0.03] hover:bg-slate-100/80 dark:hover:bg-white/[0.06] cursor-pointer"
            >
              <span class="inline-flex items-center gap-2 min-w-0">
                <Settings2 class="w-4 h-4 shrink-0 text-slate-500" />
                <span class="truncate">{t.value('editAdvancedTitle')}</span>
              </span>
              {showAdvanced ? (
                <ChevronUp class="w-4 h-4 shrink-0 text-slate-500" />
              ) : (
                <ChevronDown class="w-4 h-4 shrink-0 text-slate-500" />
              )}
            </button>

            {showAdvanced && (
              <div
                id="edit-cam-advanced-panel"
                class="p-3.5 space-y-3 border-t border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111a15]"
              >
                <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
                  <div>
                    <label
                      htmlFor="edit-cam-ip"
                      class="block text-xs font-medium mb-1 text-slate-500"
                    >
                      {t.value('cameraIp')}
                    </label>
                    <input
                      id="edit-cam-ip"
                      name="ip_address"
                      type="text"
                      value={ipAddress}
                      onInput={(e) => setIpAddress(e.target.value)}
                      required
                      class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm font-mono"
                    />
                  </div>
                  <div>
                    <label
                      htmlFor="edit-cam-onvif-port"
                      class="block text-xs font-medium mb-1 text-slate-500"
                    >
                      {t.value('onvifPort')}
                    </label>
                    <input
                      id="edit-cam-onvif-port"
                      name="onvif_port"
                      type="number"
                      min="1"
                      max="65535"
                      value={onvifPort}
                      onInput={(e) => setOnvifPort(e.target.value)}
                      class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                    />
                  </div>
                  <div>
                    <label
                      htmlFor="edit-cam-rtsp-port"
                      class="block text-xs font-medium mb-1 text-slate-500"
                    >
                      {t.value('rtspPort')}
                    </label>
                    <input
                      id="edit-cam-rtsp-port"
                      name="rtsp_port"
                      type="number"
                      min="1"
                      max="65535"
                      value={rtspPort}
                      onInput={(e) => setRtspPort(e.target.value)}
                      class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                    />
                  </div>
                </div>

                <div class="flex justify-end">
                  <button
                    type="button"
                    onClick={handleAutoReprobe}
                    disabled={probing}
                    class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-semibold border border-emerald-600 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 disabled:opacity-50 cursor-pointer"
                  >
                    <SearchCheck class="w-3.5 h-3.5" />
                    <span>{probing ? t.value('probing') : t.value('reprobeAutoBtn')}</span>
                  </button>
                </div>

                <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
                  <div class="sm:col-span-2">
                    <label
                      htmlFor="edit-cam-main-rtsp"
                      class="block text-xs font-medium mb-1 text-slate-500"
                    >
                      {t.value('mainStreamUrl')}
                    </label>
                    <input
                      id="edit-cam-main-rtsp"
                      name="main_rtsp_url"
                      type="text"
                      value={mainRtspUrl}
                      onInput={(e) => setMainRtspUrl(e.target.value)}
                      required
                      class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                    />
                  </div>
                  <div class="sm:col-span-2">
                    <label
                      htmlFor="edit-cam-sub-rtsp"
                      class="block text-xs font-medium mb-1 text-slate-500"
                    >
                      {t.value('subStreamUrl')}
                    </label>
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
                      class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                    />
                  </div>
                  <div>
                    <label
                      htmlFor="edit-cam-record-stream"
                      class="block text-xs font-medium mb-1 text-slate-500"
                    >
                      {t.value('recordStreamLabel')}
                    </label>
                    <select
                      id="edit-cam-record-stream"
                      name="record_stream"
                      value={recordStream}
                      onChange={(e) => setRecordStream(e.target.value)}
                      class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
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
                  <div>
                    <label
                      htmlFor="edit-cam-detect-source"
                      class="block text-xs font-medium mb-1 text-slate-500"
                    >
                      {t.value('detectSourceLabel')}
                    </label>
                    <select
                      id="edit-cam-detect-source"
                      name="detect_source"
                      value={detectSource}
                      onChange={(e) => setDetectSource(e.target.value)}
                      class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                    >
                      <option value="onvif">{t.value('detectOnvif')}</option>
                      <option value="sub_keyframe">{t.value('detectLuma')}</option>
                      <option value="both">{t.value('detectBoth')}</option>
                      <option value="disabled">{t.value('detectDisabled')}</option>
                    </select>
                  </div>
                  <div class="sm:col-span-2">
                    <label
                      htmlFor="edit-cam-snapshot-url"
                      class="block text-xs font-medium mb-1 text-slate-500"
                    >
                      {t.value('snapshotUrlLabel')}
                    </label>
                    <input
                      id="edit-cam-snapshot-url"
                      name="snapshot_url"
                      type="text"
                      value={snapshotUrl}
                      onInput={(e) => setSnapshotUrl(e.target.value)}
                      placeholder="http://.../onvif/snapshot"
                      class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                    />
                  </div>
                  <div class="sm:col-span-2">
                    <label
                      htmlFor="edit-cam-events-xaddr"
                      class="block text-xs font-medium mb-1 text-slate-500"
                    >
                      {t.value('eventsXaddrLabel')}
                    </label>
                    <input
                      id="edit-cam-events-xaddr"
                      name="events_xaddr"
                      type="text"
                      value={eventsXaddr}
                      onInput={(e) => setEventsXaddr(e.target.value)}
                      placeholder="http://.../onvif/event_service"
                      class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                    />
                  </div>
                  <div>
                    <label
                      htmlFor="edit-cam-ingest-engine"
                      class="block text-xs font-medium mb-1 text-slate-500"
                    >
                      {t.value('ingestEngineLabel')}
                    </label>
                    <select
                      id="edit-cam-ingest-engine"
                      name="ingest_engine"
                      value={ingestEngine}
                      onChange={(e) => setIngestEngine(e.target.value)}
                      class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                    >
                      <option value="retina">{t.value('ingestRtspNative')}</option>
                      {showGo2rtcOption && (
                        <option value="go2rtc">{t.value('ingestGo2Rtc')}</option>
                      )}
                      {showFfmpegOption && (
                        <option value="ffmpeg_fallback">{t.value('ingestFfmpegFallback')}</option>
                      )}
                    </select>
                  </div>
                  <div class="flex flex-col justify-end gap-2 pb-1">
                    <label
                      htmlFor="edit-cam-two-way"
                      class="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-slate-300 cursor-pointer"
                    >
                      <input
                        id="edit-cam-two-way"
                        name="has_two_way_audio"
                        type="checkbox"
                        checked={hasTwoWayAudio}
                        onChange={(e) => setHasTwoWayAudio(e.target.checked)}
                      />
                      <span>{t.value('hasTwoWayAudioLabel')}</span>
                    </label>
                    <label
                      htmlFor="edit-cam-ptz"
                      class="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-slate-300 cursor-pointer"
                    >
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
                      <label
                        htmlFor="edit-cam-ptz-xaddr"
                        class="block text-xs font-medium mb-1 text-slate-500"
                      >
                        {t.value('ptzXaddrLabel')}
                      </label>
                      <input
                        id="edit-cam-ptz-xaddr"
                        name="ptz_xaddr"
                        type="text"
                        value={ptzXaddr}
                        onInput={(e) => setPtzXaddr(e.target.value)}
                        placeholder="http://.../onvif/ptz_service"
                        class="w-full min-w-0 h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                      />
                    </div>
                  )}
                </div>

                <label
                  htmlFor="edit-cam-sync-time"
                  class="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-slate-300 cursor-pointer"
                >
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
                    <label
                      htmlFor="edit-cam-onvif-events"
                      class="flex items-center gap-2 text-xs font-semibold text-slate-800 dark:text-slate-200 cursor-pointer"
                    >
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
                      class="h-8 px-3 rounded-lg text-xs font-semibold border border-emerald-600 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 disabled:opacity-50 cursor-pointer"
                    >
                      {testingEvents
                        ? t.value('testingOnvifEvents')
                        : t.value('testOnvifEventsBtn')}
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
