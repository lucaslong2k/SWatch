import { hasLocaleKey, translate } from './i18n.js';

const STATUS_FALLBACK_KEY = {
  400: 'errBadRequest',
  401: 'errUnauthorized',
  403: 'errForbidden',
  404: 'errNotFound',
  408: 'errRequestTimeout',
  409: 'errConflict',
  422: 'errUnprocessable',
  423: 'errLockBusy',
  429: 'errTooManyRequests',
  499: 'errRequestAborted',
  500: 'errInternal',
  502: 'errBadGateway',
  503: 'errServiceUnavailable',
};

export function codeToLocaleKey(code) {
  if (!code || typeof code !== 'string') return null;
  const trimmed = code.trim();
  if (!trimmed) return null;
  const stripped = trimmed.replace(/^ERR_/i, '');
  const parts = stripped.split(/[^a-zA-Z0-9]+/).filter(Boolean);
  if (parts.length === 0) return null;
  const pascal = parts
    .map((p) => p.charAt(0).toUpperCase() + p.slice(1).toLowerCase())
    .join('');
  return `err${pascal}`;
}

export function localizeApiError(err, loc) {
  const code = err?.code || null;
  const params = err?.params || null;
  const status = typeof err?.status === 'number' ? err.status : 0;

  if (code) {
    const key = codeToLocaleKey(code);
    if (key && hasLocaleKey(loc, key)) {
      return translate(loc, key, params);
    }
  }

  const fallbackKey = STATUS_FALLBACK_KEY[status] || 'errUnknown';
  if (hasLocaleKey(loc, fallbackKey)) {
    return translate(loc, fallbackKey, params);
  }
  return translate(loc, 'errUnknown', params);
}
