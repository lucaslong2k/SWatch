import { useEffect, useState } from 'preact/hooks';
import { X, ArrowLeft, PlugZap, AlertCircle } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import {
  classifyCameraTargetInput,
  parseRtspConnectionTarget,
} from '../utils/targetClassifier.js';
import { isValidIpOrHost, isValidRtspUrl } from '../utils/validators.js';
import { overviewData, locale, pushToast, refreshOverview, t } from '../state/appStore.js';
import { localizeDiscoveryTier } from '../utils/statusLocalizer.js';
import { CameraWizardStep1Scan } from './CameraWizardStep1Scan.jsx';
import { CameraWizardAdvancedFields } from './CameraWizardAdvancedFields.jsx';

function isAuthFailureError(err) {
  return err?.code === 'ERR_CAMERA_AUTH_FAILED' || err?.status === 401;
}

export function CameraOnboardingWizard({ volumes, onCreated, onClose }) {
  const [step, setStep] = useState(1);
  const [sourceMode, setSourceMode] = useState('lan');

  // Step 1 state
  const [scanTarget, setScanTarget] = useState('');
  const [scanning, setScanning] = useState(false);
  const [scannedOnce, setScannedOnce] = useState(false);
  const [devices, setDevices] = useState([]);
  const [directRtspInput, setDirectRtspInput] = useState('');
  const [step1Error, setStep1Error] = useState('');

  // Step 2 essential 3 fields + inline feedback
  const [ip, setIp] = useState('');
  const [name, setName] = useState('');
  const [camUser, setCamUser] = useState('admin');
  const [camPass, setCamPass] = useState('');
  const [authError, setAuthError] = useState('');
  const [manualFallbackNotice, setManualFallbackNotice] = useState('');

  // Collapsible Advanced Options (collapsed by default)
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [onvifPort, setOnvifPort] = useState('');
  const [rtspPort, setRtspPort] = useState('554');
  const [brandHint, setBrandHint] = useState('');
  const [probeMeta, setProbeMeta] = useState(null);
  const [mainRtspUrl, setMainRtspUrl] = useState('');
  const [subRtspUrl, setSubRtspUrl] = useState('');
  const [snapshotUrl, setSnapshotUrl] = useState('');
  const [onvifXaddr, setOnvifXaddr] = useState('');
  const [ptzXaddr, setPtzXaddr] = useState('');
  const [eventsXaddr, setEventsXaddr] = useState('');
  const [onvifEventsEnabled, setOnvifEventsEnabled] = useState(false);
  const [testingEvents, setTestingEvents] = useState(false);
  const [eventsTestResult, setEventsTestResult] = useState(null);
  const [syncTimeOnvif, setSyncTimeOnvif] = useState(true);
  const [recordMode, setRecordMode] = useState('always');
  const [recordStream, setRecordStream] = useState('main');
  const [ingestEngine, setIngestEngine] = useState('retina');
  const [hasTwoWayAudio, setHasTwoWayAudio] = useState(false);
  const [volumeId, setVolumeId] = useState(volumes?.[0]?.id ? String(volumes[0].id) : '');

  const [probing, setProbing] = useState(false);
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (!overviewData.value) {
      refreshOverview();
    }
  }, []);

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === 'Escape' && !submitting && !scanning) {
        onClose?.();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [submitting, scanning, onClose]);

  const enterStep2WithLanTarget = (targetIp, dev = null) => {
    setIp(targetIp);
    setBrandHint(dev?.brand_hint || '');
    setOnvifPort('');
    setRtspPort(dev?.rtsp_port ? String(dev.rtsp_port) : '554');
    setName(`${dev?.brand_hint || 'Camera'} ${targetIp}`);
    setMainRtspUrl('');
    setSubRtspUrl('');
    setSnapshotUrl('');
    setOnvifXaddr(dev?.onvif_xaddr || '');
    setPtzXaddr('');
    setEventsXaddr('');
    setProbeMeta(null);
    setAuthError('');
    setManualFallbackNotice('');
    setShowAdvanced(false);
    setStep(2);
  };

  const handleContinueDirectRtsp = (rawOverride) => {
    const candidate = typeof rawOverride === 'string' ? rawOverride : directRtspInput;
    const parsed = parseRtspConnectionTarget(candidate);
    if (!parsed) {
      setStep1Error(t.value('wizardInvalidRtspHint'));
      return;
    }
    setStep1Error('');
    setIp(parsed.host);
    setRtspPort(parsed.port || '554');
    if (parsed.username) setCamUser(parsed.username);
    if (parsed.password) setCamPass(parsed.password);
    setName(`Camera ${parsed.host}`);
    setMainRtspUrl(parsed.url);
    setSubRtspUrl('');
    setSnapshotUrl('');
    setOnvifPort('');
    setOnvifXaddr('');
    setPtzXaddr('');
    setEventsXaddr('');
    setSyncTimeOnvif(false);
    setProbeMeta(null);
    setAuthError('');
    setManualFallbackNotice('');
    setShowAdvanced(false);
    setStep(2);
  };

  const handleScan = async () => {
    const classification = classifyCameraTargetInput(scanTarget);
    if (classification.kind === 'rtsp_url') {
      handleContinueDirectRtsp(scanTarget);
      return;
    }
    if (classification.kind === 'invalid') {
      setStep1Error(t.value(classification.reasonKey));
      return;
    }
    setStep1Error('');
    setScanning(true);
    try {
      const targetPayload =
        classification.kind === 'single_host'
          ? classification.host
          : scanTarget.trim() || 'auto';
      const data = await apiRequest('/api/v1/discovery/scan', {
        method: 'POST',
        body: { target: targetPayload },
        timeoutMs: 30_000,
      });
      setDevices(data.devices || []);
      setScannedOnce(true);
    } catch (err) {
      setStep1Error(err.message);
      pushToast(err.message, 'error');
    } finally {
      setScanning(false);
    }
  };

  const handleContinueDirectIp = () => {
    const classification = classifyCameraTargetInput(scanTarget);
    if (classification.kind !== 'single_host') {
      setStep1Error(t.value('wizardInvalidIpHint'));
      return;
    }
    setStep1Error('');
    enterStep2WithLanTarget(classification.host, null);
  };

  const runProbeRequest = async () => {
    const parsedOnvifPort = onvifPort.trim() ? Number(onvifPort) : null;
    return apiRequest('/api/v1/discovery/probe', {
      method: 'POST',
      timeoutMs: 30_000,
      body: {
        ip: ip.trim(),
        onvif_port:
          Number.isFinite(parsedOnvifPort) && parsedOnvifPort > 0 ? parsedOnvifPort : null,
        rtsp_port: Number(rtspPort) || 554,
        username: camUser,
        password: camPass,
        brand_hint: brandHint || undefined,
      },
    });
  };

  const applyProbeMetadata = (res) => {
    setProbeMeta(res);
    if (res.main_rtsp_url) setMainRtspUrl(res.main_rtsp_url);
    if (res.sub_rtsp_url) setSubRtspUrl(res.sub_rtsp_url);
    if (res.snapshot_url) setSnapshotUrl(res.snapshot_url);
    if (res.onvif_xaddr) setOnvifXaddr(res.onvif_xaddr);
    if (res.ptz_xaddr) setPtzXaddr(res.ptz_xaddr);
    if (res.events_xaddr) setEventsXaddr(res.events_xaddr);
    if (res.brand) setBrandHint(res.brand);
  };

  const handleManualReprobe = async () => {
    if (!isValidIpOrHost(ip)) {
      pushToast(t.value('wizardInvalidIpHint'), 'error');
      return;
    }
    setAuthError('');
    setManualFallbackNotice('');
    setProbing(true);
    try {
      const res = await runProbeRequest();
      applyProbeMetadata(res);
      if (!res.main_rtsp_url) {
        setManualFallbackNotice(t.value('wizardManualFallbackNotice'));
      } else {
        pushToast(
          t.value('wizardDiscoveryTierToast', {
            tier: localizeDiscoveryTier(res.tier_used, locale.value),
          }),
          'info',
        );
      }
    } catch (err) {
      if (isAuthFailureError(err)) {
        setAuthError(err.message || t.value('wizardWrongPasswordInline'));
      } else {
        pushToast(err.message, 'error');
      }
    } finally {
      setProbing(false);
    }
  };

  const handleConnectAndSave = async (e) => {
    e.preventDefault();
    setAuthError('');
    setManualFallbackNotice('');

    if (!isValidIpOrHost(ip)) {
      setShowAdvanced(true);
      pushToast(t.value('wizardInvalidIpHint'), 'error');
      return;
    }

    setSubmitting(true);
    try {
      let resolvedMain = mainRtspUrl.trim();
      let resolvedSub = subRtspUrl.trim();
      let resolvedSnap = snapshotUrl.trim();
      let resolvedOnvifXaddr = onvifXaddr.trim();
      let resolvedPtzXaddr = ptzXaddr.trim();
      let resolvedEventsXaddr = eventsXaddr.trim();
      let resolvedBrand = brandHint || probeMeta?.brand || 'Generic';
      let resolvedModel = probeMeta?.model || '';
      let resolvedHasPtz = Boolean(probeMeta?.has_ptz);
      let resolvedHasAudio = Boolean(probeMeta?.has_audio);

      if (!resolvedMain) {
        let probed;
        try {
          probed = await runProbeRequest();
        } catch (err) {
          if (isAuthFailureError(err)) {
            setAuthError(err.message || t.value('wizardWrongPasswordInline'));
          } else {
            setShowAdvanced(true);
            setManualFallbackNotice(t.value('wizardManualFallbackNotice'));
            pushToast(err.message, 'error');
          }
          return;
        }

        applyProbeMetadata(probed);
        resolvedMain = (probed.main_rtsp_url || '').trim();
        resolvedSub = (probed.sub_rtsp_url || '').trim() || resolvedSub;
        resolvedSnap = (probed.snapshot_url || '').trim() || resolvedSnap;
        resolvedOnvifXaddr = (probed.onvif_xaddr || '').trim() || resolvedOnvifXaddr;
        resolvedPtzXaddr = (probed.ptz_xaddr || '').trim() || resolvedPtzXaddr;
        resolvedEventsXaddr = (probed.events_xaddr || '').trim() || resolvedEventsXaddr;
        resolvedBrand = probed.brand || resolvedBrand;
        resolvedModel = probed.model || resolvedModel;
        resolvedHasPtz = Boolean(probed.has_ptz);
        resolvedHasAudio = Boolean(probed.has_audio);

        if (!resolvedMain || probed.tier_used === 'manual_required') {
          setShowAdvanced(true);
          setManualFallbackNotice(t.value('wizardManualFallbackNotice'));
          return;
        }
      }

      if (!isValidRtspUrl(resolvedMain)) {
        setShowAdvanced(true);
        pushToast(t.value('wizardInvalidRtspHint'), 'error');
        return;
      }
      if (!resolvedSub && recordStream === 'sub') {
        setShowAdvanced(true);
        pushToast(t.value('recordStreamSubDisabledHint'), 'error');
        return;
      }

      let resolvedOnvifPort = onvifPort.trim() ? Number(onvifPort) : 0;
      if (!resolvedOnvifPort && resolvedOnvifXaddr) {
        try {
          const parsedUrl = new URL(resolvedOnvifXaddr);
          resolvedOnvifPort = parsedUrl?.port ? Number(parsedUrl.port) : 80;
        } catch {
          resolvedOnvifPort = 80;
        }
      }

      await apiRequest('/api/v1/cameras', {
        method: 'POST',
        body: {
          name: name.trim() || `Camera ${ip.trim()}`,
          ip_address: ip.trim(),
          onvif_port: resolvedOnvifPort || 80,
          rtsp_port: Number(rtspPort) || 554,
          brand: resolvedBrand || 'Generic',
          model: resolvedModel,
          username: camUser,
          password: camPass,
          main_rtsp_url: resolvedMain,
          sub_rtsp_url: resolvedSub || null,
          snapshot_url: resolvedSnap || null,
          onvif_xaddr: resolvedOnvifXaddr || null,
          ptz_xaddr: resolvedPtzXaddr || null,
          events_xaddr: resolvedEventsXaddr || null,
          onvif_events_enabled: onvifEventsEnabled,
          sync_time_onvif: syncTimeOnvif,
          ingest_engine: ingestEngine,
          record_mode: recordMode,
          record_stream: resolvedSub ? recordStream : 'main',
          storage_volume_id: volumeId ? Number(volumeId) : null,
          has_ptz: resolvedHasPtz,
          has_audio: resolvedHasAudio,
          has_two_way_audio: hasTwoWayAudio,
        },
      });
      pushToast(t.value('cameraAddedToast'), 'info');
      onCreated();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setSubmitting(false);
    }
  };

  const handleTestOnvifEvents = async () => {
    if (!eventsXaddr.trim() && !isValidIpOrHost(ip)) {
      pushToast(t.value('wizardInvalidIpHint'), 'error');
      return;
    }
    setTestingEvents(true);
    setEventsTestResult(null);
    try {
      const parsedOnvifPort = onvifPort.trim() ? Number(onvifPort) : null;
      const res = await apiRequest('/api/v1/discovery/test-onvif-events', {
        method: 'POST',
        timeoutMs: 30_000,
        body: {
          ip: ip.trim() || null,
          onvif_port:
            Number.isFinite(parsedOnvifPort) && parsedOnvifPort > 0 ? parsedOnvifPort : null,
          events_xaddr: eventsXaddr.trim() || null,
          username: camUser,
          password: camPass,
        },
      });
      setEventsTestResult(res);
    } catch (err) {
      setEventsTestResult({ supported: false, message: err.message });
    } finally {
      setTestingEvents(false);
    }
  };

  return (
    <div class="fixed inset-0 z-50 flex items-center justify-center p-3 sm:p-4 bg-black/60 backdrop-blur-sm">
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="wizard-modal-title"
        class="w-full max-w-2xl max-h-[92dvh] flex flex-col rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden min-w-0"
      >
        {/* Header */}
        <div class="flex items-center justify-between gap-2 px-4 sm:px-5 py-3.5 border-b border-slate-200 dark:border-slate-800 shrink-0">
          <div class="min-w-0">
            <h3
              id="wizard-modal-title"
              class="font-bold text-base text-slate-900 dark:text-white truncate"
            >
              {t.value('wizardTitle')}
            </h3>
            <div class="flex flex-wrap items-center gap-1.5 mt-1 text-xs">
              <span
                class={`px-2 py-0.5 rounded-full font-semibold ${
                  step === 1
                    ? 'bg-brand-500/15 text-brand-700 dark:text-brand-300'
                    : 'bg-slate-100 dark:bg-white/5 text-slate-500'
                }`}
              >
                {t.value('wizardStep1Badge')}
              </span>
              <span class="text-slate-400">→</span>
              <span
                class={`px-2 py-0.5 rounded-full font-semibold ${
                  step === 2
                    ? 'bg-brand-500/15 text-brand-700 dark:text-brand-300'
                    : 'bg-slate-100 dark:bg-white/5 text-slate-500'
                }`}
              >
                {t.value('wizardStep2Badge')}
              </span>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label={t.value('close')}
            class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 shrink-0 cursor-pointer"
          >
            <X class="w-4 h-4" />
          </button>
        </div>

        {step === 1 && (
          <CameraWizardStep1Scan
            sourceMode={sourceMode}
            setSourceMode={setSourceMode}
            scanTarget={scanTarget}
            setScanTarget={setScanTarget}
            scanning={scanning}
            scannedOnce={scannedOnce}
            devices={devices}
            directRtspInput={directRtspInput}
            setDirectRtspInput={setDirectRtspInput}
            step1Error={step1Error}
            setStep1Error={setStep1Error}
            onScan={handleScan}
            onContinueDirectIp={handleContinueDirectIp}
            onSelectDevice={enterStep2WithLanTarget}
            onContinueDirectRtsp={handleContinueDirectRtsp}
            onClose={onClose}
          />
        )}

        {step === 2 && (
          <form onSubmit={handleConnectAndSave} class="p-4 sm:p-5 overflow-y-auto space-y-4 min-w-0">
            <div class="flex flex-wrap items-center justify-between gap-2 pb-2 border-b border-slate-200 dark:border-slate-800">
              <button
                type="button"
                onClick={() => {
                  setAuthError('');
                  setManualFallbackNotice('');
                  setStep(1);
                }}
                class="inline-flex items-center gap-1.5 text-xs font-semibold text-slate-600 dark:text-slate-300 hover:text-brand-600 dark:hover:text-brand-400 cursor-pointer"
              >
                <ArrowLeft class="w-3.5 h-3.5" />
                <span>{t.value('wizardBackStep1Btn')}</span>
              </button>
              <span class="px-2.5 py-1 rounded-full text-xs font-semibold bg-slate-100 dark:bg-white/10 text-slate-700 dark:text-slate-200 truncate max-w-full">
                {ip}
                {brandHint ? ` • ${brandHint}` : ''}
              </span>
            </div>

            <p class="text-xs text-slate-500 dark:text-slate-400">{t.value('wizardStep2Hint')}</p>

            {/* Only 3 Essential Inputs by Default */}
            <div class="space-y-3">
              <div>
                <label
                  htmlFor="wizard-cam-name"
                  class="block text-xs font-medium mb-1 text-slate-600 dark:text-slate-400"
                >
                  {t.value('cameraName')}
                </label>
                <input
                  id="wizard-cam-name"
                  name="name"
                  type="text"
                  value={name}
                  onInput={(e) => setName(e.target.value)}
                  required
                  class="w-full h-10 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                />
              </div>

              <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
                <div>
                  <label
                    htmlFor="wizard-cam-user"
                    class="block text-xs font-medium mb-1 text-slate-600 dark:text-slate-400"
                  >
                    {t.value('camUser')}
                  </label>
                  <input
                    id="wizard-cam-user"
                    name="cam_username"
                    autoComplete="off"
                    type="text"
                    value={camUser}
                    onInput={(e) => {
                      setCamUser(e.target.value);
                      setAuthError('');
                    }}
                    class="w-full h-10 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                  />
                </div>
                <div>
                  <label
                    htmlFor="wizard-cam-pass"
                    class="block text-xs font-medium mb-1 text-slate-600 dark:text-slate-400"
                  >
                    {t.value('camPass')}
                  </label>
                  <input
                    id="wizard-cam-pass"
                    name="cam_password"
                    autoComplete="new-password"
                    type="password"
                    value={camPass}
                    onInput={(e) => {
                      setCamPass(e.target.value);
                      setAuthError('');
                    }}
                    class={`w-full h-10 px-3 rounded-xl border bg-white dark:bg-[#0b110e] text-sm ${
                      authError
                        ? 'border-rose-500 focus:outline-none focus:ring-2 focus:ring-rose-500/30'
                        : 'border-slate-300 dark:border-slate-700'
                    }`}
                  />
                </div>
              </div>

              {authError && (
                <div
                  role="alert"
                  class="flex items-start gap-2 p-3 rounded-xl text-xs font-medium bg-rose-500/10 text-rose-700 dark:text-rose-300 border border-rose-500/30"
                >
                  <AlertCircle class="w-4 h-4 shrink-0 mt-0.5" />
                  <span class="break-words min-w-0">{authError}</span>
                </div>
              )}

              {manualFallbackNotice && (
                <div
                  role="status"
                  class="p-3 rounded-xl text-xs font-medium bg-amber-500/10 text-amber-800 dark:text-amber-300 border border-amber-500/30 break-words"
                >
                  {manualFallbackNotice}
                </div>
              )}
            </div>

            <CameraWizardAdvancedFields
              showAdvanced={showAdvanced}
              setShowAdvanced={setShowAdvanced}
              ip={ip}
              setIp={setIp}
              onvifPort={onvifPort}
              setOnvifPort={setOnvifPort}
              rtspPort={rtspPort}
              setRtspPort={setRtspPort}
              probing={probing}
              onManualReprobe={handleManualReprobe}
              mainRtspUrl={mainRtspUrl}
              setMainRtspUrl={setMainRtspUrl}
              subRtspUrl={subRtspUrl}
              setSubRtspUrl={setSubRtspUrl}
              recordStream={recordStream}
              setRecordStream={setRecordStream}
              recordMode={recordMode}
              setRecordMode={setRecordMode}
              ingestEngine={ingestEngine}
              setIngestEngine={setIngestEngine}
              volumes={volumes}
              volumeId={volumeId}
              setVolumeId={setVolumeId}
              eventsXaddr={eventsXaddr}
              setEventsXaddr={setEventsXaddr}
              syncTimeOnvif={syncTimeOnvif}
              setSyncTimeOnvif={setSyncTimeOnvif}
              hasTwoWayAudio={hasTwoWayAudio}
              setHasTwoWayAudio={setHasTwoWayAudio}
              onvifEventsEnabled={onvifEventsEnabled}
              setOnvifEventsEnabled={setOnvifEventsEnabled}
              testingEvents={testingEvents}
              eventsTestResult={eventsTestResult}
              onTestOnvifEvents={handleTestOnvifEvents}
            />

            <div class="flex flex-wrap justify-end gap-2 pt-3 border-t border-slate-200 dark:border-slate-800">
              <button
                type="button"
                onClick={onClose}
                class="h-9 px-4 rounded-xl text-sm font-medium border border-slate-300 dark:border-slate-700 cursor-pointer"
              >
                {t.value('cancel')}
              </button>
              <button
                type="submit"
                disabled={submitting}
                class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-sm font-semibold bg-brand-500 text-white hover:bg-brand-600 disabled:opacity-60 cursor-pointer"
              >
                <PlugZap class="w-4 h-4" />
                <span>
                  {submitting
                    ? t.value('wizardConnectingBtn')
                    : t.value('wizardConnectAndAddBtn')}
                </span>
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
}
