export const PRESERVED_TERMS = Object.freeze([
  'SWatch',
  'SWatch NVR',
  'Zero-Transcode',
  'Telegram',
  'Zalo',
  'Discord',
  'MQTT',
  'S3',
  'R2',
  'RTSP',
  'ONVIF',
  'PullPoint',
  'WS-Discovery',
  'HLS',
  'LL-HLS',
  'MSE',
  'WebRTC',
  'WHEP',
  'H.264',
  'H.265',
  'HEVC',
  'AAC',
  'Opus',
  'G.711',
  'FLAC',
  'PCM',
  'WAV',
  'MP4',
  'fMP4',
  'Micro-fMP4',
  'UTC',
  'NTP',
  'HTTP',
  'HTTPS',
  'WS',
  'WSS',
  'S.M.A.R.T',
  'Tailscale',
  '4via6',
  'IPv4',
  'IPv6',
  'CIDR',
  'LAN',
  'VPN',
  'CGNAT',
  'ULA',
  'URL',
  'URI',
  'UUID',
  'CPU',
  'RAM',
  'RSS',
  'FPS',
  'GOP',
  'GB',
  'MB',
  'KB',
  'TB',
  'B',
  'bps',
  'kbps',
  'Mbps',
  'ms',
  's',
  'h',
  'd',
  'NVR',
  'VMS',
  'PTZ',
  'RBAC',
  'TOTP',
  'JWT',
  'JSON',
  'SQLite',
  'WAL',
  'API',
  'IP',
  'DNS',
  'NAT',
  'UDP',
  'TCP',
  'TLS',
  'SSL',
  'SSH',
  'AES-256-GCM',
  'Argon2id',
  'Ed25519',
  'SHA-256',
  'HMAC-SHA256',
  'CodeProject.AI',
  'go2rtc',
  'FFmpeg',
  'smartctl',
  'systemd',
  'Linux',
  'VLC',
  'admin',
  'VI',
  'EN',
  'SW',
  'AI',
  'OS',
  'AC',
  'ID',
  'OK',
  '24h',
  '1x1',
  '2x2',
  '3x3',
  '4x4',
  'Retina',
  'Tapo',
  'Yoosee',
  'Hikvision',
  'Dahua',
  'Cloudflare',
  'AWS',
  'Backblaze B2',
  'MinIO',
  'JPEG',
  'Webhook',
  'Chat ID',
  'Endpoint',
  'Bucket',
  'Region',
]);

const PRESERVED_SET = new Set(PRESERVED_TERMS.map((term) => term.toLowerCase()));

const TECHNICAL_PATTERNS = [
  /^(rtsp|rtsps|http|https|ws|wss|mqtt|mqtts):\/\/\S+$/i,
  /^\/[\w./-]+$/,
  /^[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}$/i,
  /^[\d.,:/\-+x%°\s()[\]•|—–→←✓✗✕×⚡🎙️🔒📷#*=~?]+$/,
  /^\d{1,3}(\.\d{1,3}){3}(\/\d{1,2}|-\d{1,3}|-\d{1,3}(\.\d{1,3}){3})?(:\d+)?$/,
  /^([0-9a-f]{0,4}:){2,7}[0-9a-f]{0,4}$/i,
  /^[a-z0-9]+(-[a-z0-9]+)*(\.[a-z0-9-]+)*$/i,
];

const VIETNAMESE_DIACRITIC_RE =
  /[àáạảãâầấậẩẫăằắặẳẵèéẹẻẽêềếệểễìíịỉĩòóọỏõôồốộổỗơờớợởỡùúụủũưừứựửữỳýỵỷỹđ]/i;

export function hasVietnameseDiacritics(text) {
  return typeof text === 'string' && VIETNAMESE_DIACRITIC_RE.test(text);
}

export function isPreservedOrTechnicalText(raw) {
  if (typeof raw !== 'string') return true;
  const trimmed = raw.trim();
  if (!trimmed) return true;
  if (hasVietnameseDiacritics(trimmed)) return false;

  if (PRESERVED_SET.has(trimmed.toLowerCase())) return true;
  if (TECHNICAL_PATTERNS.some((re) => re.test(trimmed))) {
    // Exclude plain English words matched by the hostname pattern unless they have digits/dots/hyphens
    if (/^[a-z]+$/i.test(trimmed)) {
      return PRESERVED_SET.has(trimmed.toLowerCase()) || trimmed.length <= 2;
    }
    return true;
  }

  let remainder = trimmed;
  const sorted = [...PRESERVED_TERMS].sort((a, b) => b.length - a.length);
  for (const term of sorted) {
    const escaped = term.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    remainder = remainder.replace(new RegExp(`(?<![a-z0-9])${escaped}(?![a-z0-9])`, 'gi'), ' ');
  }
  remainder = remainder.replace(/[\d.,:/\-+x%°\s()[\]•|—–→←✓✗✕×⚡🎙️🔒📷#*=~?]+/g, '');
  return remainder.length === 0;
}
