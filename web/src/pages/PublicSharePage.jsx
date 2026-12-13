import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { applyTheme, locale, theme, toggleLocale } from '../state/appStore.js';
import { apiRequest } from '../utils/apiClient.js';
import { formatDateTimeMs } from '../utils/formatters.js';
import { translate } from '../utils/i18n.js';
import { supportsFlacInMp4 } from '../utils/mseCapabilities.js';
import { attemptUnmutedVideoPlay, unmuteVideoElement } from '../utils/playbackHelpers.js';

export function PublicSharePage({ token }) {
  const t = (k, params = null) => translate(locale.value, k, params);
  const videoRef = useRef(null);
  const wavAudioRef = useRef(null);
  const latestVideoUrlRef = useRef('');
  const flacMp4Supported = useMemo(() => supportsFlacInMp4(), []);
  const [info, setInfo] = useState(null);
  const [unlockToken, setUnlockToken] = useState('');
  const [password, setPassword] = useState('');
  const [errorMsg, setErrorMsg] = useState('');
  const [playerError, setPlayerError] = useState(null);
  const [loading, setLoading] = useState(true);
  const [submitting, setSubmitting] = useState(false);
  const [autoplayMuted, setAutoplayMuted] = useState(false);
  const [wavAvailable, setWavAvailable] = useState(!flacMp4Supported);

  const loadShareInfo = async (tok = '') => {
    setLoading(true);
    setErrorMsg('');
    setPlayerError(null);
    try {
      const qs = tok ? `?unlock=${encodeURIComponent(tok)}` : '';
      const data = await apiRequest(`/api/v1/public/share/${token}${qs}`);
      setInfo(data);
    } catch (err) {
      setErrorMsg(err.message || t('shareExpiredOrInvalid'));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadShareInfo();
  }, [token]);

  const handleUnlock = async (e) => {
    e.preventDefault();
    setSubmitting(true);
    setErrorMsg('');
    try {
      const res = await apiRequest(`/api/v1/public/share/${token}/unlock`, {
        method: 'POST',
        body: { password },
      });
      const utok = res?.unlock_token || '';
      setUnlockToken(utok);
      await loadShareInfo(utok);
    } catch (err) {
      setErrorMsg(err.message);
    } finally {
      setSubmitting(false);
    }
  };

  const unlockParam = unlockToken ? `unlock=${encodeURIComponent(unlockToken)}` : '';
  const useWavFallback = !flacMp4Supported && wavAvailable;
  const videoUrl = `/api/v1/public/share/${token}/video.mp4?mse=1${useWavFallback ? '&audio=strip' : ''}${unlockParam ? `&${unlockParam}` : ''}`;
  latestVideoUrlRef.current = videoUrl;
  const wavUrl = `/api/v1/public/share/${token}/audio.wav${unlockParam ? `?${unlockParam}` : ''}`;
  const downloadUrl = `/api/v1/public/share/${token}/download?format=mp4${unlockParam ? `&${unlockParam}` : ''}`;

  const syncWavAudio = (el, action) => {
    const audioEl = wavAudioRef.current;
    if (!audioEl || !useWavFallback || !el) return;
    if (action === 'play') {
      if (Math.abs(audioEl.currentTime - el.currentTime) > 0.2) {
        audioEl.currentTime = el.currentTime;
      }
      audioEl.muted = el.muted;
      audioEl.volume = el.volume;
      audioEl.playbackRate = el.playbackRate || 1;
      audioEl.play?.().catch(() => {});
    } else if (action === 'pause') {
      audioEl.pause?.();
    } else if (action === 'seek') {
      audioEl.currentTime = el.currentTime;
    } else if (action === 'volume') {
      audioEl.muted = el.muted;
      audioEl.volume = el.volume;
    } else if (action === 'rate') {
      audioEl.playbackRate = el.playbackRate || 1;
    }
  };

  const handleVideoError = async (e) => {
    if (useWavFallback) {
      setWavAvailable(false);
      return;
    }
    const code = e.currentTarget?.error?.code;
    const failedUrl = videoUrl;
    try {
      const resp = await fetch(failedUrl, {
        headers: { Range: 'bytes=0-63' },
        credentials: 'include',
      });
      if (latestVideoUrlRef.current !== failedUrl) return;
      if (resp.status === 404) {
        setPlayerError(t('playbackSegmentMissingHint'));
        return;
      }
      const codecHeader = (resp.headers.get('X-SWatch-Video-Codec') || '').toLowerCase();
      if (codecHeader === 'h265' || codecHeader === 'hevc') {
        setPlayerError(t('playbackHevcUnsupportedHint'));
        return;
      }
    } catch {
      if (latestVideoUrlRef.current !== failedUrl) return;
    }
    setPlayerError(
      t('playbackDecodeErrorHint').replace('{code}', `MEDIA_ERR_${code || 'DECODE'}`),
    );
  };

  return (
    <div class="min-h-screen bg-slate-50 dark:bg-[#08100c] text-slate-900 dark:text-slate-100 flex flex-col">
      <header class="px-4 h-14 border-b border-slate-200 dark:border-emerald-950/60 bg-white/80 dark:bg-[#0c1510]/80 backdrop-blur flex items-center justify-between gap-2">
        <div class="flex items-center gap-2 min-w-0">
          <div class="w-7 h-7 rounded-lg bg-emerald-600 text-white font-bold flex items-center justify-center text-sm shrink-0">
            S
          </div>
          <span class="font-bold text-sm truncate">{t('shareBadgePublic')}</span>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <button
            type="button"
            onClick={toggleLocale}
            aria-label={t('ariaToggleLanguage')}
            class="h-8 px-2.5 rounded-lg border border-slate-200 dark:border-emerald-950/60 text-xs font-semibold cursor-pointer"
          >
            {locale.value.toUpperCase()}
          </button>
          <button
            type="button"
            onClick={() => applyTheme(theme.value === 'dark' ? 'light' : 'dark')}
            aria-label={t('ariaToggleTheme')}
            class="h-8 px-2.5 rounded-lg border border-slate-200 dark:border-emerald-950/60 text-xs cursor-pointer"
          >
            {theme.value === 'dark' ? '☀️' : '🌙'}
          </button>
        </div>
      </header>

      <main class="flex-1 flex items-center justify-center p-4">
        <div class="w-full max-w-4xl space-y-4">
          {loading ? (
            <div class="p-10 text-center text-sm text-slate-500">{t('loadingLabel')}</div>
          ) : !info ? (
            <div class="p-8 rounded-2xl bg-white dark:bg-[#111a15] border border-rose-500/30 text-center space-y-2">
              <div class="text-rose-500 font-semibold">{t('shareExpiredOrInvalid')}</div>
              {errorMsg && <div class="text-xs text-slate-500">{errorMsg}</div>}
            </div>
          ) : info.requires_password && !info.unlocked ? (
            <form
              onSubmit={handleUnlock}
              class="max-w-md mx-auto p-6 rounded-2xl bg-white dark:bg-[#111a15] border border-slate-200 dark:border-emerald-950/60 shadow-lg space-y-4"
            >
              <h1 class="text-base font-bold text-slate-900 dark:text-white">
                🔒 {t('shareUnlockTitle')}
              </h1>
              <div class="text-xs text-slate-500 dark:text-slate-400 break-words tabular-nums">
                {info.camera_name} • {formatDateTimeMs(info.start_time_ms, locale.value)} →{' '}
                {formatDateTimeMs(info.end_time_ms, locale.value)}
              </div>
              {errorMsg && (
                <div class="p-2.5 rounded-lg bg-rose-500/10 text-rose-500 text-xs">
                  {errorMsg}
                </div>
              )}
              <input
                id="share-unlock-password"
                name="password"
                autoComplete="current-password"
                aria-label={t('shareUnlockPassword')}
                type="password"
                required
                value={password}
                onInput={(e) => setPassword(e.target.value)}
                placeholder={t('shareUnlockPassword')}
                class="w-full px-3 py-2 rounded-lg border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-sm"
              />
              <button
                type="submit"
                disabled={submitting}
                class="w-full py-2.5 rounded-lg bg-emerald-600 text-white text-sm font-semibold hover:bg-emerald-500 disabled:opacity-50 cursor-pointer"
              >
                {t('shareUnlockBtn')}
              </button>
            </form>
          ) : (
            <div class="rounded-2xl overflow-hidden bg-white dark:bg-[#111a15] border border-slate-200 dark:border-emerald-950/60 shadow-lg">
              <div class="relative bg-black">
                <video
                  ref={videoRef}
                  src={videoUrl}
                  controls
                  playsInline
                  onLoadedMetadata={(e) => {
                    if (e.currentTarget.videoWidth === 0) {
                      setPlayerError(t('playbackHevcUnsupportedHint'));
                    } else {
                      setPlayerError(null);
                    }
                    attemptUnmutedVideoPlay(e.currentTarget, {
                      speed: 1,
                      onMutedFallback: setAutoplayMuted,
                    });
                  }}
                  onPlay={(e) => syncWavAudio(e.currentTarget, 'play')}
                  onPause={(e) => syncWavAudio(e.currentTarget, 'pause')}
                  onSeeking={(e) => syncWavAudio(e.currentTarget, 'seek')}
                  onSeeked={(e) => syncWavAudio(e.currentTarget, 'seek')}
                  onRateChange={(e) => syncWavAudio(e.currentTarget, 'rate')}
                  onVolumeChange={(e) => {
                    if (!e.currentTarget.muted && autoplayMuted) {
                      setAutoplayMuted(false);
                    }
                    syncWavAudio(e.currentTarget, 'volume');
                  }}
                  onError={handleVideoError}
                  class="w-full max-h-[65vh] bg-black"
                />
                {useWavFallback && (
                  <audio
                    ref={wavAudioRef}
                    src={wavUrl}
                    preload="auto"
                    onError={() => setWavAvailable(false)}
                    class="hidden"
                  />
                )}
                {autoplayMuted && (
                  <button
                    type="button"
                    onClick={() => {
                      unmuteVideoElement(videoRef.current, setAutoplayMuted);
                      if (wavAudioRef.current) {
                        wavAudioRef.current.muted = false;
                        wavAudioRef.current.volume = 1.0;
                        wavAudioRef.current.play?.().catch(() => {});
                      }
                    }}
                    class="absolute top-3 right-3 px-3 py-1.5 rounded-full bg-emerald-600/95 hover:bg-emerald-500 text-white text-xs font-semibold shadow-lg cursor-pointer transition"
                  >
                    🔊 {t('tapToUnmuteAudio')}
                  </button>
                )}
                {playerError && (
                  <div class="px-3 py-2 bg-amber-500/15 border-t border-amber-500/30 text-amber-200 text-xs flex flex-wrap items-center justify-between gap-2">
                    <span>{playerError}</span>
                    <a
                      href={downloadUrl}
                      class="px-2.5 py-1 rounded-lg bg-amber-500/25 hover:bg-amber-500/40 text-amber-100 font-semibold"
                    >
                      ⬇ {t('shareDownloadBtn')}
                    </a>
                  </div>
                )}
              </div>
              <div class="p-4 flex flex-wrap items-center justify-between gap-3">
                <div class="space-y-1 min-w-0 flex-1">
                  <div class="text-sm font-bold text-slate-900 dark:text-white break-words">
                    {info.camera_name || t('cameraNumberLabel', { id: info.camera_id })}
                  </div>
                  <div class="text-xs text-slate-500 dark:text-slate-400 break-words tabular-nums">
                    {formatDateTimeMs(info.start_time_ms, locale.value)} →{' '}
                    {formatDateTimeMs(info.end_time_ms, locale.value)} •{' '}
                    {t('shareExpiresAt')}: {formatDateTimeMs(info.expires_at, locale.value)}
                  </div>
                </div>
                <a
                  href={downloadUrl}
                  class="h-9 inline-flex items-center justify-center px-4 rounded-xl bg-emerald-600 text-white text-xs font-semibold hover:bg-emerald-500 transition shrink-0"
                >
                  ⬇ {t('shareDownloadBtn')}
                </a>
              </div>
            </div>
          )}
        </div>
      </main>
    </div>
  );
}
