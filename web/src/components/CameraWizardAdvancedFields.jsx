import { ChevronDown, ChevronUp, SearchCheck, Settings2 } from 'lucide-preact';
import { overviewData, t } from '../state/appStore.js';

export function CameraWizardAdvancedFields({
  showAdvanced,
  setShowAdvanced,
  ip,
  setIp,
  onvifPort,
  setOnvifPort,
  rtspPort,
  setRtspPort,
  probing,
  onManualReprobe,
  mainRtspUrl,
  setMainRtspUrl,
  subRtspUrl,
  setSubRtspUrl,
  recordStream,
  setRecordStream,
  recordMode,
  setRecordMode,
  ingestEngine,
  setIngestEngine,
  volumes,
  volumeId,
  setVolumeId,
  eventsXaddr,
  setEventsXaddr,
  syncTimeOnvif,
  setSyncTimeOnvif,
  hasTwoWayAudio,
  setHasTwoWayAudio,
  onvifEventsEnabled,
  setOnvifEventsEnabled,
  testingEvents,
  eventsTestResult,
  onTestOnvifEvents,
}) {
  const showGo2rtcOption =
    Boolean(overviewData.value?.go2rtc_whep_available) || ingestEngine === 'go2rtc';
  const showFfmpegOption =
    Boolean(overviewData.value?.ffmpeg_available) || ingestEngine === 'ffmpeg_fallback';

  return (
    <div class="rounded-xl border border-slate-200 dark:border-slate-800 overflow-hidden">
      <button
        type="button"
        aria-expanded={showAdvanced}
        aria-controls="wizard-advanced-panel"
        onClick={() => setShowAdvanced((v) => !v)}
        class="w-full flex items-center justify-between gap-2 px-3.5 py-2.5 text-left text-xs font-semibold text-slate-700 dark:text-slate-200 bg-slate-50/80 dark:bg-white/[0.03] hover:bg-slate-100/80 dark:hover:bg-white/[0.06] cursor-pointer"
      >
        <span class="inline-flex items-center gap-2 min-w-0">
          <Settings2 class="w-4 h-4 shrink-0 text-slate-500" />
          <span class="truncate">{t.value('wizardAdvancedAccordionTitle')}</span>
        </span>
        {showAdvanced ? (
          <ChevronUp class="w-4 h-4 shrink-0 text-slate-500" />
        ) : (
          <ChevronDown class="w-4 h-4 shrink-0 text-slate-500" />
        )}
      </button>

      {showAdvanced && (
        <div
          id="wizard-advanced-panel"
          class="p-3.5 space-y-3 border-t border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111a15]"
        >
          <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
            <div>
              <label htmlFor="wizard-ip" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('cameraIp')}
              </label>
              <input
                id="wizard-ip"
                name="ip"
                type="text"
                value={ip}
                onInput={(e) => setIp(e.target.value)}
                required
                class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label htmlFor="wizard-onvif-port" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('onvifPort')}
              </label>
              <input
                id="wizard-onvif-port"
                name="onvif_port"
                type="number"
                placeholder={t.value('onvifPortAutoPlaceholder')}
                value={onvifPort}
                onInput={(e) => setOnvifPort(e.target.value)}
                class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label htmlFor="wizard-rtsp-port" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('rtspPort')}
              </label>
              <input
                id="wizard-rtsp-port"
                name="rtsp_port"
                type="number"
                value={rtspPort}
                onInput={(e) => setRtspPort(e.target.value)}
                class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
          </div>

          <div class="flex justify-end">
            <button
              type="button"
              onClick={onManualReprobe}
              disabled={probing}
              class="h-8 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-semibold border border-emerald-600 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 disabled:opacity-50 cursor-pointer"
            >
              <SearchCheck class="w-3.5 h-3.5" />
              <span>{probing ? t.value('probing') : t.value('wizardReprobeManualBtn')}</span>
            </button>
          </div>

          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <div class="sm:col-span-2">
              <label htmlFor="wizard-main-rtsp" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('mainStreamUrl')}
              </label>
              <input
                id="wizard-main-rtsp"
                name="main_rtsp_url"
                type="text"
                value={mainRtspUrl}
                onInput={(e) => setMainRtspUrl(e.target.value)}
                placeholder="rtsp://192.168.1.50:554/stream1"
                class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div class="sm:col-span-2">
              <label htmlFor="wizard-sub-rtsp" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('subStreamUrl')}
              </label>
              <input
                id="wizard-sub-rtsp"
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
                placeholder="rtsp://192.168.1.50:554/stream2"
                class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <div>
              <label htmlFor="wizard-record-stream" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('recordStreamLabel')}
              </label>
              <select
                id="wizard-record-stream"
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
            </div>
            <div>
              <label htmlFor="wizard-record-mode" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('recordMode')}
              </label>
              <select
                id="wizard-record-mode"
                name="record_mode"
                value={recordMode}
                onChange={(e) => setRecordMode(e.target.value)}
                class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              >
                <option value="always">{t.value('modeAlways')}</option>
                <option value="events_only">{t.value('modeEvents')}</option>
                <option value="disabled">{t.value('modeDisabled')}</option>
              </select>
            </div>
            <div>
              <label htmlFor="wizard-ingest-engine" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('ingestEngineLabel')}
              </label>
              <select
                id="wizard-ingest-engine"
                name="ingest_engine"
                value={ingestEngine}
                onChange={(e) => setIngestEngine(e.target.value)}
                class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              >
                <option value="retina">{t.value('ingestRtspNative')}</option>
                {showGo2rtcOption && <option value="go2rtc">{t.value('ingestGo2Rtc')}</option>}
                {showFfmpegOption && (
                  <option value="ffmpeg_fallback">{t.value('ingestFfmpegFallback')}</option>
                )}
              </select>
            </div>
            {volumes?.length > 0 && (
              <div>
                <label htmlFor="wizard-volume" class="block text-xs font-medium mb-1 text-slate-500">
                  {t.value('storageVolumeLabel')}
                </label>
                <select
                  id="wizard-volume"
                  name="storage_volume_id"
                  value={volumeId}
                  onChange={(e) => setVolumeId(e.target.value)}
                  class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                >
                  {volumes.map((v) => (
                    <option key={v.id} value={v.id}>
                      {v.name}
                    </option>
                  ))}
                </select>
              </div>
            )}
            <div class="sm:col-span-2">
              <label htmlFor="wizard-events-xaddr" class="block text-xs font-medium mb-1 text-slate-500">
                {t.value('eventsXaddrLabel')}
              </label>
              <input
                id="wizard-events-xaddr"
                name="events_xaddr"
                type="text"
                value={eventsXaddr}
                onInput={(e) => setEventsXaddr(e.target.value)}
                placeholder="http://192.168.1.50:2020/onvif/event_service"
                class="w-full h-9 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>
            <label
              htmlFor="wizard-sync-time"
              class="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-slate-300 cursor-pointer"
            >
              <input
                id="wizard-sync-time"
                name="sync_time_onvif"
                type="checkbox"
                checked={syncTimeOnvif}
                onChange={(e) => setSyncTimeOnvif(e.target.checked)}
                class="rounded"
              />
              <span>{t.value('syncOnvifTimeLabel')}</span>
            </label>
            <label
              htmlFor="wizard-two-way-audio"
              class="flex items-center gap-2 text-xs font-medium text-slate-700 dark:text-slate-300 cursor-pointer"
            >
              <input
                id="wizard-two-way-audio"
                name="has_two_way_audio"
                type="checkbox"
                checked={hasTwoWayAudio}
                onChange={(e) => setHasTwoWayAudio(e.target.checked)}
                class="rounded"
              />
              <span>{t.value('hasTwoWayAudioLabel')}</span>
            </label>
          </div>

          <div class="p-3 rounded-xl border border-slate-200 dark:border-slate-800 bg-slate-50/70 dark:bg-white/[0.02] space-y-2">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <label
                htmlFor="wizard-onvif-events"
                class="flex items-center gap-2 text-xs font-semibold text-slate-800 dark:text-slate-200 cursor-pointer"
              >
                <input
                  id="wizard-onvif-events"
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
                onClick={onTestOnvifEvents}
                disabled={testingEvents}
                class="h-8 px-3 rounded-lg text-xs font-semibold border border-emerald-600 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 disabled:opacity-50 cursor-pointer"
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
        </div>
      )}
    </div>
  );
}
