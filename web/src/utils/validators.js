export function isValidRtspUrl(url) {
  if (!url || typeof url !== 'string') return false;
  const trimmed = url.trim().toLowerCase();
  return trimmed.startsWith('rtsp://') || trimmed.startsWith('rtsps://');
}

export function isValidIpOrHost(host) {
  if (!host || typeof host !== 'string') return false;
  const clean = host.trim();
  return clean.length >= 2 && !/\s/.test(clean);
}

export function isValidHhmmRange(range) {
  return /^([01]\d|2[0-3]):[0-5]\d-(([01]\d|2[0-3]):[0-5]\d|24:00)$/.test(range.trim());
}

export const MIN_PASSWORD_LENGTH = 8;

export function isValidNewPassword(password) {
  return typeof password === 'string' && password.length >= MIN_PASSWORD_LENGTH;
}
