import { Radar, Link2, ArrowRight, AlertCircle } from 'lucide-preact';
import { classifyCameraTargetInput } from '../utils/targetClassifier.js';
import { t } from '../state/appStore.js';

export function CameraWizardStep1Scan({
  sourceMode,
  setSourceMode,
  scanTarget,
  setScanTarget,
  scanning,
  scannedOnce,
  devices,
  directRtspInput,
  setDirectRtspInput,
  step1Error,
  setStep1Error,
  onScan,
  onContinueDirectIp,
  onSelectDevice,
  onContinueDirectRtsp,
  onClose,
}) {
  const classification = classifyCameraTargetInput(scanTarget);

  const handleScanInputKeyDown = (e) => {
    if (e.key !== 'Enter') return;
    e.preventDefault();
    if (classification.kind === 'single_host') {
      onContinueDirectIp();
    } else if (classification.kind === 'rtsp_url') {
      onContinueDirectRtsp(scanTarget);
    } else if (!scanning) {
      onScan();
    }
  };

  return (
    <div class="p-4 sm:p-5 overflow-y-auto space-y-4 min-w-0">
      <div class="grid grid-cols-2 gap-1.5 p-1 rounded-xl bg-slate-100 dark:bg-white/5">
        <button
          type="button"
          onClick={() => {
            setSourceMode('lan');
            setStep1Error('');
          }}
          class={`h-9 px-3 rounded-lg text-xs sm:text-sm font-semibold inline-flex items-center justify-center gap-1.5 transition-colors cursor-pointer ${
            sourceMode === 'lan'
              ? 'bg-white dark:bg-[#0b110e] text-slate-900 dark:text-white shadow-sm'
              : 'text-slate-600 dark:text-slate-400 hover:text-slate-900 dark:hover:text-white'
          }`}
        >
          <Radar class="w-4 h-4 shrink-0" />
          <span class="truncate">{t.value('wizardTabLanScan')}</span>
        </button>
        <button
          type="button"
          onClick={() => {
            setSourceMode('rtsp');
            setStep1Error('');
          }}
          class={`h-9 px-3 rounded-lg text-xs sm:text-sm font-semibold inline-flex items-center justify-center gap-1.5 transition-colors cursor-pointer ${
            sourceMode === 'rtsp'
              ? 'bg-white dark:bg-[#0b110e] text-slate-900 dark:text-white shadow-sm'
              : 'text-slate-600 dark:text-slate-400 hover:text-slate-900 dark:hover:text-white'
          }`}
        >
          <Link2 class="w-4 h-4 shrink-0" />
          <span class="truncate">{t.value('wizardTabPasteRtsp')}</span>
        </button>
      </div>

      {sourceMode === 'lan' ? (
        <div class="space-y-3 min-w-0">
          <div>
            <label
              htmlFor="wizard-scan-target"
              class="block text-xs font-medium mb-1.5 text-slate-600 dark:text-slate-400"
            >
              {t.value('wizardSmartScanLabel')}
            </label>
            <div class="flex flex-col sm:flex-row gap-2">
              <input
                id="wizard-scan-target"
                name="scan_target"
                type="text"
                value={scanTarget}
                onInput={(e) => {
                  setScanTarget(e.target.value);
                  setStep1Error('');
                }}
                onKeyDown={handleScanInputKeyDown}
                placeholder={t.value('wizardSmartScanPlaceholder')}
                class="flex-1 min-w-0 h-10 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
              <button
                type="button"
                onClick={onScan}
                disabled={scanning}
                class="h-10 inline-flex items-center justify-center gap-1.5 px-4 rounded-xl text-sm font-semibold bg-brand-500 text-white hover:bg-brand-600 disabled:opacity-60 shrink-0 cursor-pointer"
              >
                <Radar class="w-4 h-4 shrink-0" />
                <span>{scanning ? t.value('scanning') : t.value('wizardScanCameraBtn')}</span>
              </button>
            </div>
          </div>

          {classification.kind === 'single_host' && (
            <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2 p-3 rounded-xl border border-emerald-500/30 bg-emerald-500/5 min-w-0">
              <div class="text-xs text-slate-700 dark:text-slate-300 min-w-0 break-all">
                <span>{t.value('wizardDetectedSingleHost')}: </span>
                <span class="font-semibold font-mono text-slate-900 dark:text-white">
                  {classification.host}
                </span>
              </div>
              <button
                type="button"
                onClick={onContinueDirectIp}
                class="h-8 inline-flex items-center justify-center gap-1 px-3 rounded-lg text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-700 shrink-0 cursor-pointer"
              >
                <span>{t.value('wizardUseDirectIpBtn')}</span>
                <ArrowRight class="w-3.5 h-3.5 shrink-0" />
              </button>
            </div>
          )}

          {classification.kind === 'rtsp_url' && (
            <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2 p-3 rounded-xl border border-emerald-500/30 bg-emerald-500/5 min-w-0">
              <div class="text-xs text-slate-700 dark:text-slate-300 min-w-0 break-all">
                <span>{t.value('wizardDetectedRtspUrl')}: </span>
                <span class="font-semibold font-mono text-slate-900 dark:text-white">
                  {classification.parsed.host}
                </span>
              </div>
              <button
                type="button"
                onClick={() => onContinueDirectRtsp(scanTarget)}
                class="h-8 inline-flex items-center justify-center gap-1 px-3 rounded-lg text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-700 shrink-0 cursor-pointer"
              >
                <span>{t.value('wizardUseRtspBtn')}</span>
                <ArrowRight class="w-3.5 h-3.5 shrink-0" />
              </button>
            </div>
          )}

          {step1Error && (
            <div
              role="alert"
              class="flex items-start gap-2 p-3 rounded-xl text-xs font-medium bg-rose-500/10 text-rose-700 dark:text-rose-300 border border-rose-500/30"
            >
              <AlertCircle class="w-4 h-4 shrink-0 mt-0.5" />
              <span class="break-words min-w-0">{step1Error}</span>
            </div>
          )}

          {devices.length > 0 && (
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5 pt-1">
              {devices.map((dev) => (
                <div
                  key={dev.ip}
                  class="flex items-center justify-between gap-2 p-3 rounded-xl border border-slate-200 dark:border-slate-700 bg-slate-50/70 dark:bg-[#0b110e] min-w-0"
                >
                  <div class="min-w-0">
                    <div class="font-semibold text-sm text-slate-900 dark:text-white truncate">
                      {dev.ip}
                    </div>
                    <div class="text-xs text-slate-500 dark:text-slate-400 truncate">
                      {dev.brand_hint || t.value('ipCameraDefaultLabel')}
                      {dev.open_ports?.length ? ` • ${(dev.open_ports || []).join(', ')}` : ''}
                    </div>
                  </div>
                  <button
                    type="button"
                    onClick={() => onSelectDevice(dev.ip, dev)}
                    class="h-8 px-3 rounded-lg text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 shrink-0 cursor-pointer"
                  >
                    {t.value('wizardSelectDeviceBtn')}
                  </button>
                </div>
              ))}
            </div>
          )}

          {scannedOnce && !scanning && devices.length === 0 && (
            <div class="p-3 rounded-xl border border-slate-200 dark:border-slate-800 text-xs text-slate-500 dark:text-slate-400">
              {t.value('wizardNoDevicesFound')}
            </div>
          )}
        </div>
      ) : (
        <div class="space-y-3 min-w-0">
          <div>
            <label
              htmlFor="wizard-direct-rtsp"
              class="block text-xs font-medium mb-1.5 text-slate-600 dark:text-slate-400"
            >
              {t.value('wizardDirectRtspLabel')}
            </label>
            <input
              id="wizard-direct-rtsp"
              name="direct_rtsp_url"
              type="text"
              value={directRtspInput}
              onInput={(e) => {
                setDirectRtspInput(e.target.value);
                setStep1Error('');
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  onContinueDirectRtsp();
                }
              }}
              placeholder={t.value('wizardDirectRtspPlaceholder')}
              class="w-full h-10 px-3 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
            />
          </div>
          {step1Error && (
            <div
              role="alert"
              class="flex items-start gap-2 p-3 rounded-xl text-xs font-medium bg-rose-500/10 text-rose-700 dark:text-rose-300 border border-rose-500/30"
            >
              <AlertCircle class="w-4 h-4 shrink-0 mt-0.5" />
              <span class="break-words min-w-0">{step1Error}</span>
            </div>
          )}
          <div class="flex justify-end">
            <button
              type="button"
              onClick={() => onContinueDirectRtsp()}
              class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-sm font-semibold bg-brand-500 text-white hover:bg-brand-600 cursor-pointer"
            >
              <span>{t.value('wizardContinueStep2Btn')}</span>
              <ArrowRight class="w-4 h-4" />
            </button>
          </div>
        </div>
      )}

      <div class="flex justify-end pt-3 border-t border-slate-200 dark:border-slate-800">
        <button
          type="button"
          onClick={onClose}
          class="h-9 px-4 rounded-xl text-sm font-medium border border-slate-300 dark:border-slate-700 cursor-pointer"
        >
          {t.value('cancel')}
        </button>
      </div>
    </div>
  );
}
