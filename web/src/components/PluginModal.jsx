import { useEffect, useState } from 'preact/hooks';
import { Save, X } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { pushToast, t } from '../state/appStore.js';

const SECRET_MASK = '••••••••';

const S3_PRESET_DEFAULTS = {
  cloudflare_r2: {
    region: 'auto',
    endpoint: 'https://<account-id>.r2.cloudflarestorage.com',
    force_path_style: true,
  },
  aws_s3: {
    region: 'us-east-1',
    endpoint: 'https://s3.us-east-1.amazonaws.com',
    force_path_style: false,
  },
  backblaze_b2: {
    region: 'us-west-004',
    endpoint: 'https://s3.us-west-004.backblazeb2.com',
    force_path_style: true,
  },
  minio: {
    region: 'us-east-1',
    endpoint: 'http://127.0.0.1:9000',
    force_path_style: true,
  },
};

export function PluginModal({ plugin, onSaved, onClose }) {
  const isEdit = Boolean(plugin);
  const cfg = plugin?.config || {};

  const [name, setName] = useState(plugin?.name || '');
  const [pluginType, setPluginType] = useState(plugin?.plugin_type || 'codeproject_ai');
  const [endpointUrl, setEndpointUrl] = useState(plugin?.endpoint_url || 'http://127.0.0.1:32168');
  const [maxFps, setMaxFps] = useState(String(plugin?.max_fps ?? 2));
  const [timeoutMs, setTimeoutMs] = useState(String(plugin?.timeout_ms ?? 2000));
  const [enabled, setEnabled] = useState(plugin?.enabled ?? true);

  // AI Vision fields
  const [apiKey, setApiKey] = useState(cfg.api_key ? SECRET_MASK : '');
  const [customModel, setCustomModel] = useState(cfg.custom_model || '');
  const [minConfidence, setMinConfidence] = useState(String(cfg.min_confidence ?? 0.45));
  const [targetLabels, setTargetLabels] = useState(
    Array.isArray(cfg.target_labels) ? cfg.target_labels.join(', ') : '',
  );

  // S3 Offsite fields
  const [providerPreset, setProviderPreset] = useState(cfg.provider_preset || 'cloudflare_r2');
  const [s3Bucket, setS3Bucket] = useState(cfg.bucket || '');
  const [s3Region, setS3Region] = useState(cfg.region || 'auto');
  const [s3AccessKey, setS3AccessKey] = useState(cfg.access_key_id || '');
  const [s3SecretKey, setS3SecretKey] = useState(cfg.secret_access_key ? SECRET_MASK : '');
  const [s3Prefix, setS3Prefix] = useState(cfg.key_prefix || 'swatch');
  const [s3PathStyle, setS3PathStyle] = useState(cfg.force_path_style ?? true);

  // MQTT & Home Assistant fields
  const [mqttBrokerHost, setMqttBrokerHost] = useState(cfg.broker_host || '127.0.0.1');
  const [mqttBrokerPort, setMqttBrokerPort] = useState(String(cfg.broker_port ?? 1883));
  const [mqttTls, setMqttTls] = useState(Boolean(cfg.tls));
  const [mqttUsername, setMqttUsername] = useState(cfg.username || '');
  const [mqttPassword, setMqttPassword] = useState(cfg.password ? SECRET_MASK : '');
  const [mqttTopicPrefix, setMqttTopicPrefix] = useState(cfg.topic_prefix || 'swatch');
  const [mqttHaPrefix, setMqttHaPrefix] = useState(cfg.ha_discovery_prefix || 'homeassistant');

  // go2rtc Sidecar fields
  const [go2rtcRtspPort, setGo2RtcRtspPort] = useState(String(cfg.rtsp_port ?? 8554));

  const [saving, setSaving] = useState(false);

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === 'Escape' && !saving) onClose?.();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [saving, onClose]);

  const handlePresetChange = (nextPreset) => {
    setProviderPreset(nextPreset);
    const defaults = S3_PRESET_DEFAULTS[nextPreset];
    if (defaults) {
      setS3Region(defaults.region);
      setS3PathStyle(defaults.force_path_style);
      if (!isEdit && (!endpointUrl || endpointUrl.includes('32168') || endpointUrl.includes('<account-id>') || endpointUrl.includes('amazonaws') || endpointUrl.includes('backblazeb2') || endpointUrl.includes('9000'))) {
        setEndpointUrl(defaults.endpoint);
      }
    }
  };

  const handleTypeChange = (nextType) => {
    setPluginType(nextType);
    if (!isEdit) {
      if (nextType === 's3_offsite') {
        const defaults = S3_PRESET_DEFAULTS[providerPreset] || S3_PRESET_DEFAULTS.cloudflare_r2;
        setEndpointUrl(defaults.endpoint);
      } else if (nextType === 'codeproject_ai') {
        setEndpointUrl('http://127.0.0.1:32168');
      } else if (nextType === 'mqtt') {
        setEndpointUrl(`mqtt://${mqttBrokerHost || '127.0.0.1'}:${mqttBrokerPort || '1883'}`);
      } else if (nextType === 'go2rtc_sidecar') {
        setEndpointUrl('http://127.0.0.1:1984');
      } else {
        setEndpointUrl('http://127.0.0.1:8000');
      }
    }
  };

  const handleSubmit = async (e) => {
    e.preventDefault();
    setSaving(true);
    try {
      const config =
        pluginType === 's3_offsite'
          ? {
              provider_preset: providerPreset,
              bucket: s3Bucket.trim(),
              region: s3Region.trim() || 'auto',
              access_key_id: s3AccessKey.trim(),
              secret_access_key: s3SecretKey.trim(),
              key_prefix: s3Prefix.trim() || 'swatch',
              force_path_style: Boolean(s3PathStyle),
            }
          : pluginType === 'mqtt'
            ? {
                broker_host: mqttBrokerHost.trim(),
                broker_port: Number(mqttBrokerPort || (mqttTls ? 8883 : 1883)),
                tls: Boolean(mqttTls),
                username: mqttUsername.trim(),
                password: mqttPassword.trim(),
                topic_prefix: mqttTopicPrefix.trim() || 'swatch',
                ha_discovery_prefix: mqttHaPrefix.trim() || 'homeassistant',
              }
            : pluginType === 'go2rtc_sidecar'
              ? {
                  endpoint_url: endpointUrl.trim(),
                  rtsp_port: Number(go2rtcRtspPort || 8554),
                }
              : {
                  api_key: apiKey.trim(),
                  custom_model: customModel.trim(),
                  min_confidence: Math.min(0.99, Math.max(0.05, Number(minConfidence || 0.45))),
                  target_labels: targetLabels
                    .split(',')
                    .map((s) => s.trim())
                    .filter(Boolean),
                };

      const payload = {
        name: name.trim(),
        endpoint_url: endpointUrl.trim(),
        max_fps: Math.min(10, Math.max(0.2, Number(maxFps || 2))),
        timeout_ms: Math.min(15000, Math.max(200, Math.round(Number(timeoutMs || 2000)))),
        enabled: Boolean(enabled),
        config,
      };

      if (isEdit) {
        await apiRequest(`/api/v1/plugins/${plugin.id}`, {
          method: 'PUT',
          body: payload,
        });
      } else {
        await apiRequest('/api/v1/plugins', {
          method: 'POST',
          body: { ...payload, plugin_type: pluginType },
        });
      }
      pushToast(t.value('savedSuccessToast'), 'info');
      onSaved();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
      onClick={() => {
        if (!saving) onClose?.();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="plugin-modal-title"
        onClick={(e) => e.stopPropagation()}
        class="w-full max-w-lg max-h-[90dvh] overflow-y-auto rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] p-5 shadow-xl space-y-4"
      >
        <div class="flex items-center justify-between gap-2">
          <h3 id="plugin-modal-title" class="text-base font-bold text-slate-900 dark:text-white">
            {isEdit ? t.value('editPluginTitle') : t.value('addPluginBtn')}
          </h3>
          <button
            type="button"
            onClick={onClose}
            aria-label={t.value('close')}
            class="p-1.5 rounded-lg text-slate-500 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
          >
            <X class="w-4 h-4" />
          </button>
        </div>

        <form onSubmit={handleSubmit} class="space-y-3 text-xs">
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label htmlFor="plugin-name" class="block space-y-1">
              <span class="font-medium text-slate-700 dark:text-slate-300">
                {t.value('pluginNameLabel')}
              </span>
              <input
                id="plugin-name"
                name="name"
                required
                value={name}
                onInput={(e) => setName(e.target.value)}
                placeholder="CodeProject.AI / R2 Bucket"
                class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white"
              />
            </label>

            <label htmlFor="plugin-type" class="block space-y-1">
              <span class="font-medium text-slate-700 dark:text-slate-300">
                {t.value('pluginTypeLabel')}
              </span>
              <select
                id="plugin-type"
                name="plugin_type"
                value={pluginType}
                disabled={isEdit}
                onChange={(e) => handleTypeChange(e.target.value)}
                class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white disabled:opacity-60"
              >
                <option value="codeproject_ai">{t.value('presetCodeProjectAi')}</option>
                <option value="vision_api">{t.value('presetVisionApi')}</option>
                <option value="local_ai_sidecar">{t.value('presetLocalSidecar')}</option>
                <option value="s3_offsite">{t.value('presetS3Offsite')}</option>
                <option value="mqtt">{t.value('pluginTypeMqtt')}</option>
                <option value="go2rtc_sidecar">{t.value('pluginTypeGo2Rtc')}</option>
              </select>
            </label>
          </div>

          <label htmlFor="plugin-endpoint" class="block space-y-1">
            <span class="font-medium text-slate-700 dark:text-slate-300">
              {t.value('pluginEndpointLabel')}
            </span>
            <input
              id="plugin-endpoint"
              name="endpoint_url"
              required
              value={endpointUrl}
              onInput={(e) => setEndpointUrl(e.target.value)}
              placeholder="http://127.0.0.1:32168"
              class="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
            />
          </label>

          {pluginType === 's3_offsite' ? (
            <div class="space-y-3 p-3 rounded-xl bg-slate-50 dark:bg-black/25 border border-slate-200 dark:border-emerald-950/50">
              <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
                <label htmlFor="plugin-s3-preset" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('s3ProviderPresetLabel')}
                  </span>
                  <select
                    id="plugin-s3-preset"
                    name="provider_preset"
                    value={providerPreset}
                    onChange={(e) => handlePresetChange(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  >
                    <option value="cloudflare_r2">Cloudflare R2</option>
                    <option value="aws_s3">AWS S3</option>
                    <option value="backblaze_b2">Backblaze B2</option>
                    <option value="minio">{t.value('s3ProviderMinioCustom')}</option>
                  </select>
                </label>

                <label htmlFor="plugin-s3-bucket" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('s3BucketLabel')}
                  </span>
                  <input
                    id="plugin-s3-bucket"
                    name="s3_bucket"
                    required
                    value={s3Bucket}
                    onInput={(e) => setS3Bucket(e.target.value)}
                    placeholder="swatch-evidence"
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  />
                </label>

                <label htmlFor="plugin-s3-region" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('s3RegionLabel')}
                  </span>
                  <input
                    id="plugin-s3-region"
                    name="s3_region"
                    value={s3Region}
                    onInput={(e) => setS3Region(e.target.value)}
                    placeholder={t.value('s3RegionAutoPlaceholder')}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  />
                </label>

                <label htmlFor="plugin-s3-prefix" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('s3KeyPrefixLabel')}
                  </span>
                  <input
                    id="plugin-s3-prefix"
                    name="s3_prefix"
                    value={s3Prefix}
                    onInput={(e) => setS3Prefix(e.target.value)}
                    placeholder="swatch"
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  />
                </label>

                <label htmlFor="plugin-s3-access-key" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('s3AccessKeyLabel')}
                  </span>
                  <input
                    id="plugin-s3-access-key"
                    name="s3_access_key"
                    autoComplete="off"
                    required
                    value={s3AccessKey}
                    onInput={(e) => setS3AccessKey(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>

                <label htmlFor="plugin-s3-secret-key" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('s3SecretKeyLabel')}
                  </span>
                  <input
                    id="plugin-s3-secret-key"
                    name="s3_secret_key"
                    autoComplete="new-password"
                    type="password"
                    required={!isEdit}
                    value={s3SecretKey}
                    onInput={(e) => setS3SecretKey(e.target.value)}
                    placeholder={isEdit ? SECRET_MASK : ''}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>
              </div>
              <label htmlFor="plugin-s3-path-style" class="flex items-center gap-2 text-slate-700 dark:text-slate-300 cursor-pointer">
                <input
                  id="plugin-s3-path-style"
                  name="s3_force_path_style"
                  type="checkbox"
                  checked={s3PathStyle}
                  onChange={(e) => setS3PathStyle(e.currentTarget.checked)}
                  class="accent-emerald-600"
                />
                <span>{t.value('s3ForcePathStyleLabel')}</span>
              </label>
            </div>
          ) : pluginType === 'mqtt' ? (
            <div class="space-y-3 p-3 rounded-xl bg-slate-50 dark:bg-black/25 border border-slate-200 dark:border-emerald-950/50">
              <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
                <label htmlFor="plugin-mqtt-host" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('mqttBrokerHostLabel')}
                  </span>
                  <input
                    id="plugin-mqtt-host"
                    name="mqtt_broker_host"
                    required
                    value={mqttBrokerHost}
                    onInput={(e) => {
                      const h = e.target.value;
                      setMqttBrokerHost(h);
                      setEndpointUrl(`${mqttTls ? 'mqtts' : 'mqtt'}://${h.trim() || '127.0.0.1'}:${mqttBrokerPort || '1883'}`);
                    }}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>
                <label htmlFor="plugin-mqtt-port" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('mqttBrokerPortLabel')}
                  </span>
                  <input
                    id="plugin-mqtt-port"
                    name="mqtt_broker_port"
                    type="number"
                    min="1"
                    max="65535"
                    value={mqttBrokerPort}
                    onInput={(e) => {
                      const p = e.target.value;
                      setMqttBrokerPort(p);
                      setEndpointUrl(`${mqttTls ? 'mqtts' : 'mqtt'}://${mqttBrokerHost.trim() || '127.0.0.1'}:${p || '1883'}`);
                    }}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  />
                </label>
                <label htmlFor="plugin-mqtt-user" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('mqttUsernameLabel')}
                  </span>
                  <input
                    id="plugin-mqtt-user"
                    name="mqtt_username"
                    autoComplete="off"
                    value={mqttUsername}
                    onInput={(e) => setMqttUsername(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  />
                </label>
                <label htmlFor="plugin-mqtt-pass" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('mqttPasswordLabel')}
                  </span>
                  <input
                    id="plugin-mqtt-pass"
                    name="mqtt_password"
                    autoComplete="new-password"
                    type="password"
                    value={mqttPassword}
                    onInput={(e) => setMqttPassword(e.target.value)}
                    placeholder={isEdit ? SECRET_MASK : ''}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>
                <label htmlFor="plugin-mqtt-prefix" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('mqttTopicPrefixLabel')}
                  </span>
                  <input
                    id="plugin-mqtt-prefix"
                    name="mqtt_topic_prefix"
                    value={mqttTopicPrefix}
                    onInput={(e) => setMqttTopicPrefix(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>
                <label htmlFor="plugin-mqtt-ha-prefix" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('mqttHaPrefixLabel')}
                  </span>
                  <input
                    id="plugin-mqtt-ha-prefix"
                    name="mqtt_ha_prefix"
                    value={mqttHaPrefix}
                    onInput={(e) => setMqttHaPrefix(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>
              </div>
              <label htmlFor="plugin-mqtt-tls" class="flex items-center gap-2 text-slate-700 dark:text-slate-300 cursor-pointer">
                <input
                  id="plugin-mqtt-tls"
                  name="mqtt_tls"
                  type="checkbox"
                  checked={mqttTls}
                  onChange={(e) => {
                    const checked = e.currentTarget.checked;
                    setMqttTls(checked);
                    setEndpointUrl(`${checked ? 'mqtts' : 'mqtt'}://${mqttBrokerHost.trim() || '127.0.0.1'}:${mqttBrokerPort || (checked ? '8883' : '1883')}`);
                  }}
                  class="accent-emerald-600"
                />
                <span>{t.value('mqttTlsLabel')}</span>
              </label>
            </div>
          ) : pluginType === 'go2rtc_sidecar' ? (
            <div class="space-y-3 p-3 rounded-xl bg-slate-50 dark:bg-black/25 border border-slate-200 dark:border-emerald-950/50">
              <label htmlFor="plugin-go2rtc-port" class="block space-y-1">
                <span class="font-medium text-slate-700 dark:text-slate-300">
                  {t.value('go2rtcRtspPortLabel')}
                </span>
                <input
                  id="plugin-go2rtc-port"
                  name="go2rtc_rtsp_port"
                  type="number"
                  min="1"
                  max="65535"
                  value={go2rtcRtspPort}
                  onInput={(e) => setGo2RtcRtspPort(e.target.value)}
                  class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                />
              </label>
            </div>
          ) : (
            <div class="space-y-3 p-3 rounded-xl bg-slate-50 dark:bg-black/25 border border-slate-200 dark:border-emerald-950/50">
              <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
                <label htmlFor="plugin-ai-key" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('aiApiKeyLabel')}
                  </span>
                  <input
                    id="plugin-ai-key"
                    name="ai_api_key"
                    autoComplete="new-password"
                    type="password"
                    value={apiKey}
                    onInput={(e) => setApiKey(e.target.value)}
                    placeholder={isEdit ? SECRET_MASK : ''}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono"
                  />
                </label>

                <label htmlFor="plugin-ai-model" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('aiCustomModelLabel')}
                  </span>
                  <input
                    id="plugin-ai-model"
                    name="ai_custom_model"
                    value={customModel}
                    onInput={(e) => setCustomModel(e.target.value)}
                    placeholder="yolov5net"
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  />
                </label>

                <label htmlFor="plugin-ai-min-conf" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('aiMinConfidenceLabel')}
                  </span>
                  <input
                    id="plugin-ai-min-conf"
                    name="ai_min_confidence"
                    type="number"
                    step="0.05"
                    min="0.05"
                    max="0.99"
                    value={minConfidence}
                    onInput={(e) => setMinConfidence(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  />
                </label>

                <label htmlFor="plugin-ai-labels" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('aiTargetLabelsLabel')}
                  </span>
                  <input
                    id="plugin-ai-labels"
                    name="ai_target_labels"
                    value={targetLabels}
                    onInput={(e) => setTargetLabels(e.target.value)}
                    placeholder={t.value('aiTargetLabelsExamplePlaceholder')}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  />
                </label>
              </div>

              <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
                <label htmlFor="plugin-max-fps" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('pluginMaxFpsLabel')}
                  </span>
                  <input
                    id="plugin-max-fps"
                    name="max_fps"
                    type="number"
                    step="0.2"
                    min="0.2"
                    max="10"
                    value={maxFps}
                    onInput={(e) => setMaxFps(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  />
                </label>
                <label htmlFor="plugin-timeout-ms" class="block space-y-1">
                  <span class="font-medium text-slate-700 dark:text-slate-300">
                    {t.value('pluginTimeoutMsLabel')}
                  </span>
                  <input
                    id="plugin-timeout-ms"
                    name="timeout_ms"
                    type="number"
                    step="100"
                    min="200"
                    max="15000"
                    value={timeoutMs}
                    onInput={(e) => setTimeoutMs(e.target.value)}
                    class="w-full px-2.5 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#0c1510] text-slate-900 dark:text-white"
                  />
                </label>
              </div>
            </div>
          )}

          {isEdit && (
            <p class="text-[11px] text-slate-500 dark:text-slate-400">
              {t.value('secretUnchangedHint')}
            </p>
          )}

          <label htmlFor="plugin-enabled" class="flex items-center gap-2 text-slate-700 dark:text-slate-300 cursor-pointer">
            <input
              id="plugin-enabled"
              name="enabled"
              type="checkbox"
              checked={enabled}
              onChange={(e) => setEnabled(e.currentTarget.checked)}
              class="accent-emerald-600"
            />
            <span>{t.value('pluginEnabledLabel')}</span>
          </label>

          <div class="flex flex-wrap justify-end gap-2 pt-2 border-t border-slate-200 dark:border-emerald-950/60">
            <button
              type="button"
              onClick={onClose}
              class="h-9 px-3.5 rounded-xl border border-slate-200 dark:border-slate-800 text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
            >
              {t.value('cancel')}
            </button>
            <button
              type="submit"
              disabled={saving}
              class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl font-semibold bg-emerald-600 text-white hover:bg-emerald-500 disabled:opacity-50 cursor-pointer"
            >
              <Save class="w-3.5 h-3.5" />
              <span>{t.value('save')}</span>
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
