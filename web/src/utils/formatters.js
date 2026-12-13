import { activeLocale } from './i18n.js';

export function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`;
}

export function formatBitrate(bps) {
  if (!Number.isFinite(bps) || bps <= 0) return '0 bps';
  if (bps >= 1_000_000) return `${(bps / 1_000_000).toFixed(2)} Mbps`;
  if (bps >= 1_000) return `${(bps / 1_000).toFixed(0)} kbps`;
  return `${bps} bps`;
}

export function formatDurationMs(ms, locale = activeLocale.value) {
  if (!Number.isFinite(ms) || ms <= 0) return '0s';
  const totalSecs = Math.floor(ms / 1000);
  const mins = Math.floor(totalSecs / 60);
  const secs = totalSecs % 60;
  const minUnit = locale === 'vi' ? 'p' : 'm';
  return mins > 0 ? `${mins}${minUnit} ${secs}s` : `${secs}s`;
}

export function formatDateTimeMs(ms, locale = 'vi') {
  if (!ms) return '—';
  const d = new Date(ms);
  return d.toLocaleString(locale === 'vi' ? 'vi-VN' : 'en-US', {
    hour12: false,
  });
}

export function formatMbToGb(mb) {
  if (!Number.isFinite(mb) || mb <= 0) return '0 MB';
  if (mb >= 1024) return `${(mb / 1024).toFixed(1)} GB`;
  return `${Math.round(mb)} MB`;
}

export function formatDurationLocale(ms, locale = 'vi') {
  if (!Number.isFinite(ms) || ms <= 0) return '0s';
  const totalSecs = Math.floor(ms / 1000);
  const hours = Math.floor(totalSecs / 3600);
  const mins = Math.floor((totalSecs % 3600) / 60);
  const secs = totalSecs % 60;
  const minUnit = locale === 'vi' ? 'p' : 'm';
  const hrUnit = locale === 'vi' ? 'g' : 'h';
  if (hours > 0) return `${hours}${hrUnit} ${mins}${minUnit}`;
  if (mins > 0) return `${mins}${minUnit} ${secs}s`;
  return `${secs}s`;
}

export function formatDateHeader(dateObj, locale = 'vi') {
  const dd = String(dateObj.getDate()).padStart(2, '0');
  const mm = String(dateObj.getMonth() + 1).padStart(2, '0');
  const yyyy = dateObj.getFullYear();
  return locale === 'vi' ? `${dd}/${mm}/${yyyy}` : `${mm}/${dd}/${yyyy}`;
}
