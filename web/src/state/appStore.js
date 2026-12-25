import { signal, computed } from '@preact/signals';
import {
  detectInitialLocale,
  ensureLocaleLoaded,
  setActiveLocale,
  translate,
} from '../utils/i18n.js';
import { apiRequest, setMustChangePasswordHandler } from '../utils/apiClient.js';
import { createSingleFlight } from '../utils/pollingScheduler.js';

const memoryStorage = new Map();
export const safeStorage = {
  get(key) {
    try { return localStorage.getItem(key) ?? memoryStorage.get(key) ?? null; }
    catch { return memoryStorage.get(key) ?? null; }
  },
  set(key, value) {
    memoryStorage.set(key, value);
    try { localStorage.setItem(key, value); } catch { /* sandboxed iframe */ }
  },
  remove(key) {
    memoryStorage.delete(key);
    try { localStorage.removeItem(key); } catch { /* sandboxed iframe */ }
  },
};
const savedTheme = safeStorage.get('swatch_theme') || 'dark';
const savedLocale = setActiveLocale(detectInitialLocale());
ensureLocaleLoaded(savedLocale);

export const theme = signal(savedTheme);
export const locale = signal(savedLocale);
export const currentPage = signal('overview');
export const authUser = signal(null);
export const authChecked = signal(false);
export const mustChangePassword = signal(false);
export const overviewData = signal(null);
export const toasts = signal([]);
export const showBackupModal = signal(false);
export const showUsersModal = signal(false);
export const liveEvents = signal([]);
export const unreadEventsCount = signal(0);
export const kioskMode = signal(false);
export const playbackJumpTarget = signal(null);
export const hardwareHealth = signal(null);
export const alertModeState = signal({
  alert_mode: 'away',
  alerts_snoozed_until_ms: 0,
  is_snoozed: false,
  snooze_remaining_secs: 0,
  eco_power_save: false,
});
export const storageVolumes = signal([]);
export const pluginsList = signal([]);
export const notificationChannels = signal([]);
export const alertRules = signal([]);
export const lastOffsiteSync = signal(null);
export const camerasList = signal([]);
export const lastCameraStatusEvent = signal(null);
export const updateStatus = signal(null);

function patchCameraWithStatusEvent(cam, ev) {
  if (!cam || Number(cam.id) !== Number(ev.camera_id)) return cam;
  const nextStatus = ev.status || (ev.type === 'CameraSignalLost' ? 'offline' : cam.status);
  const prevRuntime = cam.runtime || {};
  return {
    ...cam,
    status: nextStatus || cam.status,
    runtime: {
      ...prevRuntime,
      status: nextStatus || prevRuntime.status,
      video_codec: ev.video_codec ?? prevRuntime.video_codec,
      audio_codec: ev.audio_codec ?? prevRuntime.audio_codec,
      width: ev.width ?? prevRuntime.width ?? 0,
      height: ev.height ?? prevRuntime.height ?? 0,
      fps: ev.fps ?? prevRuntime.fps ?? 0,
      bitrate_bps: ev.bitrate_bps ?? prevRuntime.bitrate_bps ?? 0,
    },
  };
}

export function applyCameraStatusEvent(ev) {
  if (!ev || ev.camera_id == null) return;
  lastCameraStatusEvent.value = { ...ev, received_at_ms: Date.now() };
  if (Array.isArray(camerasList.value) && camerasList.value.length > 0) {
    camerasList.value = camerasList.value.map((cam) => patchCameraWithStatusEvent(cam, ev));
  }
  if (overviewData.value && Array.isArray(overviewData.value.cameras)) {
    overviewData.value = {
      ...overviewData.value,
      cameras: overviewData.value.cameras.map((cam) => patchCameraWithStatusEvent(cam, ev)),
    };
  }
}

export const t = computed(() => (key, params = null) => translate(locale.value, key, params));

export function applyTheme(next) {
  theme.value = next;
  safeStorage.set('swatch_theme', next);
  if (next === 'dark') {
    document.documentElement.classList.add('dark');
  } else {
    document.documentElement.classList.remove('dark');
  }
}

export function toggleTheme() {
  applyTheme(theme.value === 'dark' ? 'light' : 'dark');
}

export async function toggleLocale() {
  const next = locale.value === 'vi' ? 'en' : 'vi';
  try {
    await ensureLocaleLoaded(next);
  } catch {
    return;
  }
  setActiveLocale(next);
  locale.value = next;
  safeStorage.set('swatch_locale', next);
}

const toastTimers = new Map();

export function dismissToast(id) {
  const timer = toastTimers.get(id);
  if (timer) {
    clearTimeout(timer);
    toastTimers.delete(id);
  }
  toasts.value = toasts.value.filter((item) => item.id !== id);
}

export function pushToast(message, kind = 'info') {
  if (!message) return;
  const id = Date.now() + Math.random();
  const next = [...toasts.value, { id, message, kind }];
  if (next.length > 5) {
    const evicted = next.slice(0, next.length - 5);
    for (const item of evicted) {
      const tmr = toastTimers.get(item.id);
      if (tmr) {
        clearTimeout(tmr);
        toastTimers.delete(item.id);
      }
    }
  }
  toasts.value = next.slice(-5);
  const timer = setTimeout(() => {
    toastTimers.delete(id);
    toasts.value = toasts.value.filter((item) => item.id !== id);
  }, 4000);
  toastTimers.set(id, timer);
}

function hasSessionHint() {
  if (typeof document !== 'undefined') {
    const hasCookie = document.cookie
      .split(';')
      .some((part) => part.trim() === 'swatch_logged_in=1');
    if (hasCookie) return true;
  }
  try {
    return safeStorage.get('swatch_logged_in') === '1';
  } catch {
    return false;
  }
}

export function markSessionActive() {
  try {
    safeStorage.set('swatch_logged_in', '1');
  } catch {
  }
}

export function clearSessionHint() {
  try {
    safeStorage.remove('swatch_logged_in');
  } catch {
  }
  if (typeof document !== 'undefined') {
    document.cookie = 'swatch_logged_in=; SameSite=Strict; Path=/; Max-Age=0';
  }
}

export async function refreshSession({ force = false } = {}) {
  if (!force && !hasSessionHint()) {
    authUser.value = null;
    authChecked.value = true;
    return;
  }
  try {
    const me = await apiRequest('/api/v1/auth/me');
    authUser.value = me;
    mustChangePassword.value = Boolean(me?.user?.must_change_password);
    markSessionActive();
  } catch {
    authUser.value = null;
    mustChangePassword.value = false;
    clearSessionHint();
  } finally {
    authChecked.value = true;
  }
}

setMustChangePasswordHandler(() => {
  mustChangePassword.value = true;
});

export async function logout() {
  if (overviewRefreshTimer) {
    clearTimeout(overviewRefreshTimer);
    overviewRefreshTimer = null;
  }
  await apiRequest('/api/v1/auth/logout', { method: 'POST' }).catch(() => null);
  clearSessionHint();
  mustChangePassword.value = false;
  authUser.value = null;
  showBackupModal.value = false;
  showUsersModal.value = false;
  kioskMode.value = false;
  overviewData.value = null;
  camerasList.value = [];
  liveEvents.value = [];
  unreadEventsCount.value = 0;
  hardwareHealth.value = null;
  storageVolumes.value = [];
  pluginsList.value = [];
  notificationChannels.value = [];
  alertRules.value = [];
  lastOffsiteSync.value = null;
  updateStatus.value = null;
}

export async function changePassword(currentPassword, newPassword) {
  await apiRequest('/api/v1/auth/change-password', {
    method: 'POST',
    body: { current_password: currentPassword, new_password: newPassword },
  });
  mustChangePassword.value = false;
  markSessionActive();
  await refreshSession({ force: true });
}

let lastOverviewFetchAt = 0;
let overviewRefreshTimer = null;

export const refreshOverview = createSingleFlight(async () => {
  lastOverviewFetchAt = Date.now();
  try {
    overviewData.value = await apiRequest('/api/v1/system/overview');
  } catch (err) {
    pushToast(err.message, 'error');
  }
});

export function scheduleOverviewRefresh() {
  if (currentPage.value !== 'overview') return;
  if (typeof document !== 'undefined' && document.hidden) return;
  const elapsed = Date.now() - lastOverviewFetchAt;
  if (elapsed >= 5000) {
    if (overviewRefreshTimer) {
      clearTimeout(overviewRefreshTimer);
      overviewRefreshTimer = null;
    }
    refreshOverview();
  } else if (!overviewRefreshTimer) {
    overviewRefreshTimer = setTimeout(() => {
      overviewRefreshTimer = null;
      if (currentPage.value === 'overview' && (typeof document === 'undefined' || !document.hidden)) {
        refreshOverview();
      }
    }, 5000 - elapsed);
  }
}

export const refreshHardwareHealth = createSingleFlight(async () => {
  try {
    hardwareHealth.value = await apiRequest('/api/v1/health/hardware');
  } catch {
  }
});

export async function refreshAlertMode() {
  try {
    alertModeState.value = await apiRequest('/api/v1/system/alert-mode');
  } catch {
  }
}

export async function refreshStorageVolumes({ throwOnError = false, silent = false } = {}) {
  try {
    storageVolumes.value = (await apiRequest('/api/v1/storage/volumes')) || [];
    return storageVolumes.value;
  } catch (err) {
    if (!silent) pushToast(err.message, 'error');
    if (throwOnError) throw err;
    return null;
  }
}

export async function refreshPlugins({ throwOnError = false } = {}) {
  try {
    pluginsList.value = (await apiRequest('/api/v1/plugins')) || [];
    return pluginsList.value;
  } catch (err) {
    if (throwOnError) throw err;
    return null;
  }
}

export async function refreshNotificationChannels({ throwOnError = false } = {}) {
  try {
    notificationChannels.value = (await apiRequest('/api/v1/notifications/channels')) || [];
    return notificationChannels.value;
  } catch (err) {
    if (throwOnError) throw err;
    return null;
  }
}

export async function refreshAlertRules({ throwOnError = false } = {}) {
  try {
    alertRules.value = (await apiRequest('/api/v1/notifications/rules')) || [];
    return alertRules.value;
  } catch (err) {
    if (throwOnError) throw err;
    return null;
  }
}

export async function refreshUpdateStatus() {
  try {
    updateStatus.value = await apiRequest('/api/v1/system/update/status');
  } catch {
  }
}

applyTheme(savedTheme);
