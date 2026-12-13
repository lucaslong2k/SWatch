import { translate } from './i18n.js';

const STATUS_KEY_MAP = {
  online: 'statusOnline',
  offline: 'statusOffline',
  recording: 'statusRecording',
  connecting: 'statusConnecting',
  error: 'statusError',
  degraded: 'statusDegraded',
  full_paused: 'statusFullPaused',
  missing_meta: 'statusMissingMeta',
  completed: 'statusCompleted',
  in_progress: 'statusInProgress',
  recovered: 'statusRecovered',
  passed: 'statusPassed',
  warning: 'statusWarning',
  failing: 'statusFailing',
  unavailable: 'statusUnavailable',
  active: 'statusActive',
  disabled: 'statusDisabled',
  pending: 'statusPending',
  synced: 'statusSynced',
  failed: 'statusFailed',
  skipped: 'statusSkipped',
};

const ROLE_KEY_MAP = {
  admin: 'roleAdmin',
  operator: 'roleOperator',
  viewer: 'roleViewer',
};

const ALERT_MODE_KEY_MAP = {
  home: 'modeHome',
  away: 'modeAway',
  night: 'modeNight',
};

const EVENT_TYPE_KEY_MAP = {
  ai_object: 'triggerAiObject',
  motion: 'triggerMotion',
  tamper: 'triggerTamper',
  line_crossing: 'triggerLineCrossing',
  onvif: 'triggerOnvif',
  ac_power_lost: 'triggerAcPowerLost',
  battery_critical: 'triggerBatteryCritical',
  storage_floor: 'triggerStorageFloor',
  smart_warning: 'triggerSmartWarning',
};

const CHANNEL_TYPE_KEY_MAP = {
  telegram: 'channelTelegramBot',
  zalo_bot: 'channelZaloBot',
  zalo_oa: 'channelZaloOa',
  zalo_bridge: 'channelZaloBridge',
  discord: 'channelDiscord',
  webhook: 'channelGenericWebhook',
};

const UPDATER_STATE_KEY_MAP = {
  idle: 'updaterStateIdle',
  checking: 'updaterStateChecking',
  available: 'updaterStateAvailable',
  awaiting_confirmation: 'updaterStateAvailable',
  docker_manual: 'updaterStateAvailable',
  downloading: 'updaterStateDownloading',
  verifying: 'updaterStateVerifying',
  staged: 'updaterStateStaged',
  applying: 'updaterStateApplying',
  up_to_date: 'updaterStateUpToDate',
  rolled_back: 'updaterStateRolledBack',
  rejected: 'updaterStateRejected',
  error: 'updaterStateError',
  disabled: 'updaterStateDisabled',
};

const DISCOVERY_TIER_KEY_MAP = {
  onvif: 'discoveryTierOnvif',
  brand_rtsp: 'discoveryTierBrandRtsp',
  manual_required: 'discoveryTierManualRequired',
};

export function localizeStatus(status, loc) {
  const norm = String(status || '').trim().toLowerCase();
  const key = STATUS_KEY_MAP[norm];
  return key ? translate(loc, key) : String(status || '');
}

export function localizeRole(role, loc) {
  const norm = String(role || '').trim().toLowerCase();
  const key = ROLE_KEY_MAP[norm];
  return key ? translate(loc, key) : String(role || '');
}

export function localizeAlertMode(mode, loc) {
  const norm = String(mode || '').trim().toLowerCase();
  const key = ALERT_MODE_KEY_MAP[norm];
  return key ? translate(loc, key) : String(mode || '');
}

export function localizeEventType(type, loc) {
  const norm = String(type || '').trim().toLowerCase();
  const key = EVENT_TYPE_KEY_MAP[norm];
  return key ? translate(loc, key) : String(type || '');
}

export function localizeChannelType(type, loc) {
  const norm = String(type || '').trim().toLowerCase();
  const key = CHANNEL_TYPE_KEY_MAP[norm];
  return key ? translate(loc, key) : String(type || '');
}

export function localizeUpdaterState(state, loc) {
  const norm = String(state || '').trim().toLowerCase();
  const key = UPDATER_STATE_KEY_MAP[norm];
  return key ? translate(loc, key) : String(state || '');
}

export function localizeDiscoveryTier(tier, loc) {
  const norm = String(tier || '').trim().toLowerCase();
  const key = DISCOVERY_TIER_KEY_MAP[norm];
  return key ? translate(loc, key) : String(tier || '');
}

export function localizeSmartReport(report, loc) {
  if (!report) return translate(loc, 'statusUnavailable');
  if (Array.isArray(report.message_items) && report.message_items.length > 0) {
    return report.message_items
      .map((item) => translate(loc, item.key, item.params || null))
      .filter(Boolean)
      .join('; ');
  }
  if (report.message_key) {
    return translate(loc, report.message_key, report.message_params || null);
  }
  if (report.status === 'passed') {
    return translate(loc, 'smartStatusOk');
  }
  if (report.status === 'unavailable') {
    return translate(loc, 'smartUnavailable');
  }
  return localizeStatus(report.status, loc);
}
