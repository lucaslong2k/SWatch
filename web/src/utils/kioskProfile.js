const STORAGE_KEY = 'swatch_live_layout_v1';
const ALLOWED_LAYOUTS = new Set(['1x1', '2x2', '3x3', '4x4', '1+5']);
const ALLOWED_STREAMS = new Set(['sub', 'main']);

const DEFAULT_PROFILE = {
  layout: '2x2',
  globalStream: 'sub',
  focusedCamId: null,
  kiosk: false,
  userPinnedLayout: false,
};

export function loadLiveLayoutProfile() {
  if (typeof window === 'undefined' || !window.localStorage) {
    return { ...DEFAULT_PROFILE };
  }
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) {
      return { ...DEFAULT_PROFILE };
    }
    const parsed = JSON.parse(raw);
    const layout = ALLOWED_LAYOUTS.has(parsed?.layout) ? parsed.layout : '2x2';
    const globalStream = ALLOWED_STREAMS.has(parsed?.globalStream) ? parsed.globalStream : 'sub';
    const focusedCamId =
      typeof parsed?.focusedCamId === 'number' && Number.isFinite(parsed.focusedCamId)
        ? parsed.focusedCamId
        : null;
    const kiosk = Boolean(parsed?.kiosk);
    const userPinnedLayout = Boolean(parsed?.userPinnedLayout);
    return { layout, globalStream, focusedCamId, kiosk, userPinnedLayout };
  } catch {
    return { ...DEFAULT_PROFILE };
  }
}

export function saveLiveLayoutProfile({
  layout,
  globalStream,
  focusedCamId = null,
  kiosk = false,
  userPinnedLayout = false,
}) {
  if (typeof window === 'undefined' || !window.localStorage) return;
  try {
    const payload = {
      layout: ALLOWED_LAYOUTS.has(layout) ? layout : '2x2',
      globalStream: ALLOWED_STREAMS.has(globalStream) ? globalStream : 'sub',
      focusedCamId:
        typeof focusedCamId === 'number' && Number.isFinite(focusedCamId) ? focusedCamId : null,
      kiosk: Boolean(kiosk),
      userPinnedLayout: Boolean(userPinnedLayout),
    };
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
  } catch {
    // Ignore storage quota or private-mode errors
  }
}
