export class ApiError extends Error {
  constructor(message, status, code = null, details = null) {
    super(message);
    this.status = status;
    this.code = code;
    this.grantCommand = details?.grant_command || null;
  }
}

export const MUST_CHANGE_PASSWORD_CODE = 'MUST_CHANGE_PASSWORD';
export const STORAGE_PERMISSION_REQUIRED_CODE = 'STORAGE_PERMISSION_REQUIRED';

let mustChangePasswordHandler = null;

export function setMustChangePasswordHandler(handler) {
  mustChangePasswordHandler = handler;
}

export const DEFAULT_API_TIMEOUT_MS = 12_000;

export async function apiRequest(path, options = {}) {
  const {
    method = 'GET',
    body,
    headers = {},
    timeoutMs = DEFAULT_API_TIMEOUT_MS,
    signal: externalSignal,
  } = options;
  const reqHeaders = { ...headers };
  let finalBody = body;

  if (body !== undefined && !(body instanceof FormData) && typeof body !== 'string') {
    reqHeaders['Content-Type'] = 'application/json';
    finalBody = JSON.stringify(body);
  }

  const controller = new AbortController();
  let timedOut = false;
  let timer = null;

  const onExternalAbort = () => controller.abort();
  if (externalSignal) {
    if (externalSignal.aborted) {
      controller.abort();
    } else {
      externalSignal.addEventListener('abort', onExternalAbort, { once: true });
    }
  }

  if (typeof timeoutMs === 'number' && timeoutMs > 0) {
    timer = setTimeout(() => {
      timedOut = true;
      controller.abort();
    }, timeoutMs);
  }

  let res;
  try {
    res = await fetch(path, {
      method,
      headers: reqHeaders,
      body: finalBody,
      credentials: 'include',
      signal: controller.signal,
    });
  } catch (err) {
    if (err && err.name === 'AbortError') {
      if (timedOut) {
        throw new ApiError(`Request timeout (${Math.round(timeoutMs / 1000)}s)`, 408);
      }
      throw new ApiError('Request aborted', 499);
    }
    throw err;
  } finally {
    if (timer) clearTimeout(timer);
    if (externalSignal) {
      externalSignal.removeEventListener('abort', onExternalAbort);
    }
  }

  const text = await res.text();
  let json = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = null;
  }

  if (!res.ok) {
    const msg = json?.message || json?.error || `HTTP ${res.status}`;
    const code = json?.code || null;
    if (res.status === 403 && code === MUST_CHANGE_PASSWORD_CODE && mustChangePasswordHandler) {
      mustChangePasswordHandler();
    }
    throw new ApiError(msg, res.status, code, json);
  }

  if (json && typeof json === 'object' && 'success' in json) {
    if (!json.success) {
      throw new ApiError(json.message || 'Lỗi không xác định', res.status);
    }
    return json.data;
  }
  return json;
}
