import { signal } from '@preact/signals';

const loadedLocales = {};
const inFlightLoads = {};

export const i18nVersion = signal(0);
export const activeLocale = signal('vi');

export function normalizeLocale(loc) {
  if (typeof loc === 'string' && /^en(\b|[-_])/i.test(loc.trim())) {
    return 'en';
  }
  return 'vi';
}

export function detectInitialLocale(
  storage = undefined,
  nav = typeof globalThis !== 'undefined' ? globalThis.navigator : null,
) {
  try {
    const store = storage === undefined ? globalThis.localStorage : storage;
    const saved = store?.getItem?.('swatch_locale');
    if (saved === 'vi' || saved === 'en') {
      return saved;
    }
  } catch {
    // Ignore storage access errors in restricted contexts
  }

  const candidate =
    (Array.isArray(nav?.languages) && nav.languages.find((item) => typeof item === 'string' && item.trim())) ||
    nav?.language ||
    '';

  if (typeof candidate === 'string' && candidate.trim().length > 0) {
    return /^vi(\b|[-_])/i.test(candidate.trim()) ? 'vi' : 'en';
  }
  return 'vi';
}

export function setActiveLocale(loc) {
  const normalized = normalizeLocale(loc);
  activeLocale.value = normalized;
  if (typeof document !== 'undefined' && document.documentElement) {
    document.documentElement.lang = normalized;
  }
  return normalized;
}

export function registerLocaleDict(loc, dict) {
  const target = normalizeLocale(loc);
  loadedLocales[target] = dict || {};
  i18nVersion.value += 1;
}

export function isLocaleLoaded(loc) {
  i18nVersion.value;
  return Boolean(loadedLocales[normalizeLocale(loc)]);
}

export function hasLocaleKey(loc, key) {
  i18nVersion.value;
  const target = normalizeLocale(loc);
  return (
    typeof loadedLocales[target]?.[key] === 'string' ||
    typeof loadedLocales.vi?.[key] === 'string' ||
    typeof loadedLocales.en?.[key] === 'string'
  );
}

export function ensureLocaleLoaded(loc) {
  const target = normalizeLocale(loc);
  if (loadedLocales[target]) {
    return Promise.resolve(loadedLocales[target]);
  }
  if (inFlightLoads[target]) {
    return inFlightLoads[target];
  }

  const loader =
    target === 'en'
      ? () => import('../locales/en.js')
      : () => import('../locales/vi.js');

  inFlightLoads[target] = loader()
    .then((mod) => {
      const dict = mod?.default || mod || {};
      loadedLocales[target] = dict;
      i18nVersion.value += 1;
      return dict;
    })
    .finally(() => {
      delete inFlightLoads[target];
    });

  return inFlightLoads[target];
}

export function interpolateTemplate(template, params = null) {
  if (typeof template !== 'string') {
    return String(template ?? '');
  }
  if (!template.includes('{')) {
    return template;
  }
  return template
    .replace(/\{([a-zA-Z0-9_]+)\}/g, (_, name) => {
      if (params && params[name] !== undefined && params[name] !== null) {
        return String(params[name]);
      }
      return '';
    })
    .replace(/  +/g, ' ')
    .trim();
}

export function translate(loc, key, params = null) {
  i18nVersion.value;
  const target = normalizeLocale(loc);
  const raw =
    loadedLocales[target]?.[key] ??
    loadedLocales.vi?.[key] ??
    loadedLocales.en?.[key] ??
    key;
  return interpolateTemplate(raw, params);
}
