const IPV4_STRICT_RE = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/;
const IPV4_RANGE_PREFIX_RE = /^\d{1,3}(\.\d{1,3}){3}$/;
const RFC1123_LABEL_RE = /^[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?$/;

function isValidIpv4(raw) {
  const match = raw.match(IPV4_STRICT_RE);
  if (!match) return false;
  for (let i = 1; i <= 4; i += 1) {
    const part = match[i];
    if (part.length > 1 && part.startsWith('0')) return false;
    const num = Number(part);
    if (!Number.isInteger(num) || num < 0 || num > 255) return false;
  }
  return true;
}

function isValidIpv6(raw) {
  const stripped = raw.startsWith('[') && raw.endsWith(']') ? raw.slice(1, -1) : raw;
  if (!stripped || !stripped.includes(':') || /\s/.test(stripped)) return false;

  let body = stripped;
  let maxGroups = 8;
  const lastColon = body.lastIndexOf(':');
  const tail = body.slice(lastColon + 1);
  if (tail.includes('.')) {
    if (!isValidIpv4(tail)) return false;
    body = body.slice(0, lastColon);
    if (body.endsWith(':')) {
      if (body === ':') {
        body = '::';
      } else {
        return false;
      }
    }
    maxGroups = 6;
  }

  const parts = body.split('::');
  if (parts.length > 2) return false;
  const left = parts[0] ? parts[0].split(':') : [];
  const right = parts.length === 2 && parts[1] ? parts[1].split(':') : [];
  const groups = [...left, ...right];

  if (groups.some((g) => !/^[0-9a-fA-F]{1,4}$/.test(g))) return false;
  if (parts.length === 2) {
    return groups.length < maxGroups;
  }
  return groups.length === maxGroups;
}

function isValidRfc1123Hostname(raw) {
  if (!raw || raw.length > 253 || /\s/.test(raw)) return false;
  if (raw.startsWith('.') || raw.endsWith('.')) return false;
  const labels = raw.split('.');
  if (labels.length === 0) return false;
  for (const label of labels) {
    if (!RFC1123_LABEL_RE.test(label)) return false;
  }
  if (labels.every((label) => /^\d+$/.test(label))) return false;
  if (labels.length === 1 && /^0x[0-9a-f]+$/i.test(labels[0])) return false;
  return true;
}

function safeDecodeComponent(value) {
  if (!value) return '';
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}

export function isValidHostnameOrIp(raw) {
  if (typeof raw !== 'string') return false;
  const clean = raw.trim();
  if (!clean || /\s/.test(clean)) return false;
  if (clean.startsWith('[') || clean.endsWith(']')) {
    return clean.startsWith('[') && clean.endsWith(']') && isValidIpv6(clean);
  }
  if (clean.includes(':')) {
    return isValidIpv6(clean);
  }
  if (isValidIpv4(clean)) return true;
  return isValidRfc1123Hostname(clean);
}

export function parseRtspConnectionTarget(rawUrl) {
  if (typeof rawUrl !== 'string') return null;
  const trimmed = rawUrl.trim();
  const lower = trimmed.toLowerCase();
  if (!lower.startsWith('rtsp://') && !lower.startsWith('rtsps://')) {
    return null;
  }
  try {
    const parsedUrl = new URL(trimmed);
    const host = (parsedUrl.hostname || '').replace(/^\[|\]$/g, '');
    if (!isValidHostnameOrIp(host)) return null;
    if (parsedUrl.port) {
      const portNum = Number(parsedUrl.port);
      if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) return null;
    }
    return {
      url: trimmed,
      host,
      port: parsedUrl.port || '554',
      username: safeDecodeComponent(parsedUrl.username),
      password: safeDecodeComponent(parsedUrl.password),
    };
  } catch {
    return null;
  }
}

export function classifyCameraTargetInput(raw) {
  const clean = typeof raw === 'string' ? raw.trim() : '';
  if (!clean || clean.toLowerCase() === 'auto') {
    return { kind: 'auto' };
  }

  const lower = clean.toLowerCase();
  if (lower.startsWith('rtsp://') || lower.startsWith('rtsps://')) {
    const parsed = parseRtspConnectionTarget(clean);
    if (parsed) {
      return { kind: 'rtsp_url', parsed };
    }
    return { kind: 'invalid', reasonKey: 'wizardInvalidRtspHint' };
  }

  const dashIdx = clean.indexOf('-');
  const isIpv4DashRange =
    dashIdx > 0 && IPV4_RANGE_PREFIX_RE.test(clean.slice(0, dashIdx));
  if (clean.includes(',') || clean.includes('/') || isIpv4DashRange) {
    return { kind: 'range_or_cidr', target: clean };
  }

  if (isValidHostnameOrIp(clean)) {
    return { kind: 'single_host', host: clean.replace(/^\[|\]$/g, '') };
  }

  return { kind: 'invalid', reasonKey: 'wizardInvalidIpHint' };
}
