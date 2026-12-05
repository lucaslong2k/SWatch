import { signal } from '@preact/signals';

const loadedLocales = {};
const inFlightLoads = {};

export const i18nVersion = signal(0);

export function normalizeLocale(loc) {
  return loc === 'en' ? 'en' : 'vi';
}

export function isLocaleLoaded(loc) {
  i18nVersion.value;
  return Boolean(loadedLocales[normalizeLocale(loc)]);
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

export function translate(loc, key) {
  i18nVersion.value;
  const target = normalizeLocale(loc);
  return loadedLocales[target]?.[key] ?? loadedLocales.vi?.[key] ?? loadedLocales.en?.[key] ?? key;
}
