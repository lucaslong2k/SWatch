import assert from 'node:assert/strict';
import test from 'node:test';

import viDict from '../src/locales/vi.js';
import enDict from '../src/locales/en.js';
import {
  detectInitialLocale,
  interpolateTemplate,
  normalizeLocale,
  registerLocaleDict,
  translate,
} from '../src/utils/i18n.js';
import { codeToLocaleKey, localizeApiError } from '../src/utils/errorLocalizer.js';
import {
  localizeAlertMode,
  localizeChannelType,
  localizeDiscoveryTier,
  localizeEventType,
  localizeRole,
  localizeSmartReport,
  localizeStatus,
  localizeUpdaterState,
} from '../src/utils/statusLocalizer.js';
import {
  formatBitrate,
  formatBytes,
  formatDateHeader,
  formatDateTimeMs,
  formatDurationLocale,
  formatDurationMs,
  formatMbToGb,
} from '../src/utils/formatters.js';
import {
  isValidHhmmRange,
  isValidIpOrHost,
  isValidNewPassword,
  isValidRtspUrl,
} from '../src/utils/validators.js';
import {
  applyClockOnDay,
  dayBoundsMs,
  msToTimeInput,
  probePlaybackVideoError,
  resolvePlayRangeForTs,
  syncCompanionAudio,
  toLocalDateStr,
} from '../src/utils/playbackHelpers.js';
import { classifyCameraTargetInput, parseRtspConnectionTarget } from '../src/utils/targetClassifier.js';
import { hasVietnameseDiacritics, isPreservedOrTechnicalText } from '../src/utils/preservedTerms.js';
import {
  getMseMimeForCodec,
  isG711AudioCodec,
} from '../src/utils/mseCapabilities.js';
import { scanSourceForViolations, validateCatalogs } from './checkI18n.mjs';
import { checkSourceIdentifiers } from './typecheck.mjs';

registerLocaleDict('vi', viDict);
registerLocaleDict('en', enDict);

test('i18n: locale normalization, browser detection, and template interpolation', () => {
  assert.equal(normalizeLocale('en-US'), 'en');
  assert.equal(normalizeLocale('vi-VN'), 'vi');
  assert.equal(normalizeLocale(null), 'vi');

  const emptyStorage = { getItem: () => null };
  assert.equal(detectInitialLocale(emptyStorage, { language: 'en-GB' }), 'en');
  assert.equal(detectInitialLocale(emptyStorage, { language: 'vi-VN' }), 'vi');
  assert.equal(detectInitialLocale(emptyStorage, { language: 'ja-JP' }), 'en');
  assert.equal(
    detectInitialLocale({ getItem: (k) => (k === 'swatch_locale' ? 'vi' : null) }, { language: 'en-US' }),
    'vi',
  );

  const rendered = interpolateTemplate('Camera #{id}: {label} ({missing})', { id: 3, label: 'Motion' });
  assert.equal(rendered, 'Camera #3: Motion ()');
  assert.ok(!rendered.includes('{'));
  assert.equal(translate('en', 'navOverview'), 'Overview');
  assert.equal(translate('vi', 'navOverview'), 'Tổng quan');
});

test('errorLocalizer: maps backend codes & HTTP fallbacks cleanly in VI and EN', () => {
  assert.equal(codeToLocaleKey('ERR_STORAGE_IN_USE'), 'errStorageInUse');
  assert.equal(codeToLocaleKey('MUST_CHANGE_PASSWORD'), 'errMustChangePassword');
  assert.equal(codeToLocaleKey('STORAGE_PERMISSION_REQUIRED'), 'errStoragePermissionRequired');
  assert.equal(codeToLocaleKey('ERR_STORAGE_DEVICE_DISCONNECTED'), 'errStorageDeviceDisconnected');
  assert.equal(codeToLocaleKey(''), null);

  const enTimeout = localizeApiError({ code: 'ERR_REQUEST_TIMEOUT', status: 408, params: { seconds: 12 } }, 'en');
  const viTimeout = localizeApiError({ code: 'ERR_REQUEST_TIMEOUT', status: 408, params: { seconds: 12 } }, 'vi');
  assert.ok(enTimeout.includes('12'));
  assert.ok(viTimeout.includes('12'));
  assert.ok(!hasVietnameseDiacritics(enTimeout));

  const unknownEn = localizeApiError({ code: 'ERR_FUTURE_CODE', status: 503 }, 'en');
  assert.equal(unknownEn, enDict.errServiceUnavailable);
  assert.equal(localizeApiError({ status: 0 }, 'vi'), viDict.errUnknown);
});

test('statusLocalizer: localizes statuses, roles, modes, events, updater, and SMART reports', () => {
  assert.equal(localizeStatus('recording', 'en'), 'Recording');
  assert.equal(localizeStatus('recording', 'vi'), 'Đang ghi');
  assert.equal(localizeRole('operator', 'en'), 'Operator');
  assert.equal(localizeAlertMode('night', 'vi'), 'Ban đêm');
  assert.equal(localizeEventType('ai_object', 'en'), 'AI Object');
  assert.equal(localizeChannelType('zalo_oa', 'en'), 'Zalo OA API v3');
  assert.equal(localizeUpdaterState('awaiting_confirmation', 'en'), 'Update Available');
  assert.equal(localizeDiscoveryTier('brand_rtsp', 'vi'), viDict.discoveryTierBrandRtsp);

  const smartMulti = localizeSmartReport(
    {
      status: 'warning',
      message_items: [
        { key: 'smartBadSectors', params: { count: 4 } },
        { key: 'smartHighTemp', params: { temp: 58 } },
      ],
    },
    'en',
  );
  assert.ok(smartMulti.includes('4') && smartMulti.includes('58'));
  assert.equal(localizeSmartReport({ status: 'passed' }, 'en'), enDict.smartStatusOk);
  assert.equal(localizeSmartReport(null, 'vi'), viDict.statusUnavailable);
});

test('formatters: bytes, bitrate, durations, and dates', () => {
  assert.equal(formatBytes(0), '0 B');
  assert.equal(formatBytes(1536), '1.5 KB');
  assert.equal(formatBytes(2 * 1024 * 1024 * 1024), '2.0 GB');

  assert.equal(formatBitrate(0), '0 bps');
  assert.equal(formatBitrate(512_000), '512 kbps');
  assert.equal(formatBitrate(2_500_000), '2.50 Mbps');

  assert.equal(formatDurationMs(65_000, 'vi'), '1p 5s');
  assert.equal(formatDurationMs(65_000, 'en'), '1m 5s');
  assert.equal(formatDurationLocale(3_900_000, 'en'), '1h 5m');
  assert.equal(formatMbToGb(2048), '2.0 GB');
  assert.equal(formatDateTimeMs(0, 'en'), '—');
  assert.equal(formatDateHeader(new Date(2026, 11, 13), 'vi'), '13/12/2026');
  assert.equal(formatDateHeader(new Date(2026, 11, 13), 'en'), '12/13/2026');
});

test('validators & targetClassifier: RTSP, host/IP, HH:MM ranges, password', () => {
  assert.equal(isValidRtspUrl('rtsp://192.168.1.10:554/stream1'), true);
  assert.equal(isValidRtspUrl('rtsps://cam.local/live'), true);
  assert.equal(isValidRtspUrl('http://192.168.1.10'), false);

  assert.equal(isValidIpOrHost('192.168.1.50'), true);
  assert.equal(isValidIpOrHost('192-168-1-61-via-1'), true);
  assert.equal(isValidIpOrHost('fd7a:115c:a1e0::1'), true);
  assert.equal(isValidIpOrHost('bad host!'), false);

  assert.equal(isValidHhmmRange('08:00-18:30'), true);
  assert.equal(isValidHhmmRange('00:00-24:00'), true);
  assert.equal(isValidHhmmRange('25:00-26:00'), false);

  assert.equal(isValidNewPassword('12345678'), true);
  assert.equal(isValidNewPassword('short'), false);

  const rtspParsed = parseRtspConnectionTarget('rtsp://admin:pass%40123@10.0.0.5:554/h264');
  assert.equal(rtspParsed.host, '10.0.0.5');
  assert.equal(rtspParsed.username, 'admin');
  assert.equal(rtspParsed.password, 'pass@123');
  assert.equal(classifyCameraTargetInput('192.168.1.0/24').kind, 'range_or_cidr');
  assert.equal(classifyCameraTargetInput('').kind, 'auto');
});

test('playbackHelpers: timeline bounds, range resolution, audio sync & error probing', async () => {
  const sampleMs = new Date(2026, 5, 15, 14, 30, 5).getTime();
  const dateStr = toLocalDateStr(sampleMs);
  assert.equal(dateStr, '2026-06-15');
  assert.equal(msToTimeInput(sampleMs), '14:30:05');

  const [dayStart, dayEnd] = dayBoundsMs(dateStr);
  assert.equal(dayEnd - dayStart, 86_400_000);
  const clockMs = applyClockOnDay(dateStr, '14:30:05');
  assert.equal(clockMs, sampleMs);

  const bands = [
    { start_ms: dayStart + 10_000, end_ms: dayStart + 60_000 },
    { start_ms: dayStart + 120_000, end_ms: dayStart + 240_000 },
  ];
  const inside = resolvePlayRangeForTs(bands, dayStart + 20_000, dayEnd);
  assert.equal(inside.from, dayStart + 20_000);
  assert.equal(inside.to, dayStart + 60_000);

  const gap = resolvePlayRangeForTs(bands, dayStart + 90_000, dayEnd);
  assert.equal(gap.from, dayStart + 120_000);
  assert.equal(resolvePlayRangeForTs([], dayStart, dayEnd), null);

  let paused = false;
  const audioEl = { currentTime: 0, playbackRate: 1, muted: false, volume: 1, pause: () => { paused = true; }, play: async () => {} };
  const videoEl = { currentTime: 5.5, playbackRate: 2, muted: true, volume: 0.5 };
  syncCompanionAudio(audioEl, videoEl, 'play', 1);
  assert.equal(audioEl.currentTime, 5.5);
  assert.equal(audioEl.playbackRate, 2);
  assert.equal(audioEl.muted, true);
  syncCompanionAudio(audioEl, videoEl, 'pause', 1);
  assert.equal(paused, true);

  const missingMsg = await probePlaybackVideoError({
    failedUrl: '/api/v1/recordings/1/play.mp4',
    errorCode: 4,
    translate: (k, p) => translate('en', k, p),
    fetchImpl: async () => ({ status: 404, headers: new Headers() }),
  });
  assert.equal(missingMsg, enDict.playbackSegmentMissingHint);

  const hevcMsg = await probePlaybackVideoError({
    failedUrl: '/api/v1/recordings/1/play.mp4',
    errorCode: 3,
    translate: (k, p) => translate('en', k, p),
    fetchImpl: async () => ({ status: 200, headers: new Headers({ 'X-SWatch-Video-Codec': 'h265' }) }),
  });
  assert.equal(hevcMsg, enDict.playbackHevcUnsupportedHint);
});

test('mseCapabilities & preservedTerms: codec helpers & i18n scanner rules', () => {
  assert.equal(isG711AudioCodec('pcma'), true);
  assert.equal(isG711AudioCodec('aac'), false);
  assert.equal(getMseMimeForCodec('h264', 'pcmu'), 'video/mp4; codecs="avc1.4d401f"');
  assert.equal(getMseMimeForCodec('h264', 'aac'), 'video/mp4; codecs="avc1.4d401f, mp4a.40.2"');

  assert.equal(isPreservedOrTechnicalText('RTSP / ONVIF'), true);
  assert.equal(isPreservedOrTechnicalText('Save Camera'), false);

  assert.equal(validateCatalogs(viDict, enDict).length, 0);
  const bad = scanSourceForViolations('src/pages/Test.jsx', 'export const x = () => <div>Untranslated</div>;', new Set());
  assert.ok(bad.length >= 1);
});

test('typecheck scope walker: catches out-of-scope / undeclared identifiers across sibling effects', () => {
  const broken = checkSourceIdentifiers(
    `
      export function Demo({ useEffect }) {
        useEffect(() => {
          let rebuildPending = false;
          return () => { rebuildPending = true; };
        }, []);
        useEffect(() => {
          if (rebuildPending) return;
        }, []);
        return <div />;
      }
    `,
    'Demo.jsx',
  );
  assert.equal(broken.length, 1);
  assert.equal(broken[0].name, 'rebuildPending');

  const valid = checkSourceIdentifiers(
    `
      export function Ok({ useEffect }) {
        useEffect(() => {
          let cancelled = false;
          if (cancelled) return;
        }, []);
        return <div />;
      }
    `,
    'Ok.jsx',
  );
  assert.equal(valid.length, 0);
});
