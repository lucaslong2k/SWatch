import { HelpHint } from '../components/HelpHint.jsx';
import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { RotateCcw, RotateCw, SkipForward } from 'lucide-preact';
import { LazyView } from '../components/LazyView.jsx';
import { TimelineScrubber } from '../components/TimelineScrubber.jsx';

const loadShareLinkModal = () => import('../components/ShareLinkModal.jsx');
import {
  locale,
  playbackJumpTarget,
  pushToast,
} from '../state/appStore.js';
import { apiRequest } from '../utils/apiClient.js';
import { formatDateTimeMs } from '../utils/formatters.js';
import { translate } from '../utils/i18n.js';
import { navigate, replaceRouteQuery, routeQuery } from '../utils/router.js';
import {
  canPlayHevcVideo,
  isG711AudioCodec,
  supportsFlacInMp4,
} from '../utils/mseCapabilities.js';
import {
  applyClockOnDay,
  attemptUnmutedVideoPlay,
  dayBoundsMs,
  msToTimeInput,
  probePlaybackVideoError,
  resolvePlayRangeForTs,
  syncCompanionAudio,
  toLocalDateStr,
  unmuteVideoElement,
} from '../utils/playbackHelpers.js';

export function PlaybackPage() {
  const t = (k, params = null) => translate(locale.value, k, params);
  const videoRef = useRef(null);
  const wavAudioRef = useRef(null);
  const latestVideoUrlRef = useRef('');
  const flacMp4Supported = useMemo(() => supportsFlacInMp4(), []);

  const [cameras, setCameras] = useState([]);
  const [selectedCamId, setSelectedCamId] = useState('');
  const [overrideStream, setOverrideStream] = useState('');
  const [effectiveStream, setEffectiveStream] = useState('');
  const [dateStr, setDateStr] = useState(() => toLocalDateStr(Date.now()));
  const [zoomHours, setZoomHours] = useState(24);
  const [timeline, setTimeline] = useState(null);
  const [playheadMs, setPlayheadMs] = useState(null);
  const [playRange, setPlayRange] = useState(null);
  const [speed, setSpeed] = useState(1);
  const [fromClock, setFromClock] = useState('00:00:00');
  const [toClock, setToClock] = useState('23:59:59');
  const [showShareModal, setShowShareModal] = useState(false);
  const [shareLinks, setShareLinks] = useState([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [autoplayMuted, setAutoplayMuted] = useState(false);
  const [playerError, setPlayerError] = useState(null);
  const [forceFlacRetry, setForceFlacRetry] = useState(false);

  const selectedCam = cameras.find((c) => String(c.id) === selectedCamId);
  const requestedStream = overrideStream || selectedCam?.record_stream || 'main';
  const activeStream = effectiveStream || requestedStream;

  const loadShareLinks = async () => {
    try {
      const res = await apiRequest('/api/v1/share');
      setShareLinks(res?.items || []);
    } catch {
      return;
    }
  };

  const readUrlTarget = () => {
    const q = routeQuery.value || {};
    const cam = q.cam ? String(q.cam) : '';
    const tsNum = q.ts ? Number(q.ts) : 0;
    const tsMs = Number.isFinite(tsNum) && tsNum > 0 ? tsNum : null;
    const stream = q.stream === 'sub' || q.stream === 'main' ? q.stream : '';
    return { cam, tsMs, stream };
  };

  const loadInitialCameras = () => {
    setLoading(true);
    setLoadError('');
    return apiRequest('/api/v1/cameras')
      .then((res) => {
        const list = res?.items || res || [];
        setCameras(list);
        const urlTarget = readUrlTarget();
        const jump = playbackJumpTarget.value;
        const preferredCam =
          (urlTarget.cam && list.some((c) => String(c.id) === urlTarget.cam) ? urlTarget.cam : '') ||
          (jump?.cameraId ? String(jump.cameraId) : '');
        const preferredTs = urlTarget.tsMs || jump?.tsMs || null;
        const preferredStream = urlTarget.stream || jump?.streamType || '';
        if (preferredStream) {
          setOverrideStream(preferredStream);
        }
        if (preferredCam) {
          setSelectedCamId(preferredCam);
          if (preferredTs) {
            setDateStr(toLocalDateStr(preferredTs));
          }
        } else if (list.length > 0) {
          setSelectedCamId(String(list[0].id));
          if (preferredTs) {
            setDateStr(toLocalDateStr(preferredTs));
          }
        }
      })
      .catch((err) => {
        setLoadError(err.message);
        pushToast(err.message, 'error');
      })
      .finally(() => setLoading(false));
  };

  useEffect(() => {
    let active = true;
    setLoading(true);
    setLoadError('');
    apiRequest('/api/v1/cameras')
      .then((res) => {
        if (!active) return;
        const list = res?.items || res || [];
        setCameras(list);
        const urlTarget = readUrlTarget();
        const jump = playbackJumpTarget.value;
        const preferredCam =
          (urlTarget.cam && list.some((c) => String(c.id) === urlTarget.cam) ? urlTarget.cam : '') ||
          (jump?.cameraId ? String(jump.cameraId) : '');
        const preferredTs = urlTarget.tsMs || jump?.tsMs || null;
        const preferredStream = urlTarget.stream || jump?.streamType || '';
        if (preferredStream) {
          setOverrideStream(preferredStream);
        }
        if (preferredCam) {
          setSelectedCamId(preferredCam);
          if (preferredTs) {
            setDateStr(toLocalDateStr(preferredTs));
          }
        } else if (list.length > 0) {
          setSelectedCamId(String(list[0].id));
          if (preferredTs) {
            setDateStr(toLocalDateStr(preferredTs));
          }
        }
      })
      .catch((err) => {
        if (!active) return;
        setLoadError(err.message);
        pushToast(err.message, 'error');
      })
      .finally(() => {
        if (active) setLoading(false);
      });

    loadShareLinks();
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    const urlTarget = readUrlTarget();
    const jump = playbackJumpTarget.value;
    const targetCam = urlTarget.cam || (jump?.cameraId ? String(jump.cameraId) : '');
    const targetTs = urlTarget.tsMs || jump?.tsMs || null;
    const targetStream = urlTarget.stream || jump?.streamType || '';
    if (targetStream && targetStream !== overrideStream) {
      setOverrideStream(targetStream);
    }
    if (!targetCam || !selectedCamId) return;
    if (targetCam !== selectedCamId) {
      setSelectedCamId(targetCam);
      if (targetTs) {
        setDateStr(toLocalDateStr(targetTs));
      }
    }
  }, [playbackJumpTarget.value, routeQuery.value?.cam, routeQuery.value?.ts, routeQuery.value?.stream]);

  useEffect(() => {
    if (!selectedCamId || !dateStr) return;
    let active = true;
    const [dayStart, dayEnd] = dayBoundsMs(dateStr);
    setLoading(true);
    setPlayerError(null);
    setForceFlacRetry(false);
    apiRequest(
      `/api/v1/recordings/${selectedCamId}/timeline?from=${dayStart}&to=${dayEnd}&stream=${encodeURIComponent(requestedStream)}`,
    )
      .then((data) => {
        if (!active) return;
        setTimeline(data);
        setEffectiveStream(data?.stream || requestedStream);
        const urlTarget = readUrlTarget();
        const jump = playbackJumpTarget.value;
        let targetTs = null;
        if (urlTarget.tsMs && (!urlTarget.cam || urlTarget.cam === selectedCamId)) {
          if (urlTarget.tsMs >= dayStart && urlTarget.tsMs < dayEnd) {
            targetTs = urlTarget.tsMs;
          } else {
            replaceRouteQuery({
              cam: selectedCamId,
              ts: null,
              stream: overrideStream || null,
            });
          }
        } else if (
          jump &&
          String(jump.cameraId) === selectedCamId &&
          jump.tsMs &&
          jump.tsMs >= dayStart &&
          jump.tsMs < dayEnd
        ) {
          targetTs = jump.tsMs;
        }
        if (targetTs === null && data?.bands?.length > 0) {
          targetTs = data.bands[data.bands.length - 1].start_ms;
        }
        if (jump && String(jump.cameraId) === selectedCamId) {
          playbackJumpTarget.value = null;
        }
        const resolved =
          targetTs !== null ? resolvePlayRangeForTs(data?.bands, targetTs, dayEnd) : null;
        if (resolved) {
          setPlayheadMs(resolved.from);
          setPlayRange(resolved);
          setFromClock(msToTimeInput(resolved.from));
          setToClock(msToTimeInput(resolved.to));
        } else {
          setPlayheadMs(dayStart);
          setPlayRange(null);
        }
      })
      .catch((err) => {
        if (active) pushToast(err.message, 'error');
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [selectedCamId, dateStr, requestedStream]);

  useEffect(() => {
    if (videoRef.current) {
      videoRef.current.playbackRate = speed;
    }
    if (wavAudioRef.current) {
      wavAudioRef.current.playbackRate = speed;
    }
  }, [speed, playRange]);

  const attemptUnmutedPlay = (el) => {
    attemptUnmutedVideoPlay(el, { speed, onMutedFallback: setAutoplayMuted });
  };

  const handleUnmuteClick = () => {
    unmuteVideoElement(videoRef.current, setAutoplayMuted);
    if (wavAudioRef.current) {
      wavAudioRef.current.muted = false;
      wavAudioRef.current.volume = 1.0;
      wavAudioRef.current.play?.().catch(() => {});
    }
  };

  const handleDateChange = (nextDate) => {
    if (!nextDate || nextDate === dateStr) return;
    setDateStr(nextDate);
    setPlayerError(null);
    setForceFlacRetry(false);
    replaceRouteQuery({
      cam: selectedCamId || null,
      ts: null,
      stream: overrideStream || null,
    });
  };

  const [viewFromMs, viewToMs] = useMemo(() => {
    const [dayStart, dayEnd] = dayBoundsMs(dateStr);
    if (zoomHours >= 24 || !playheadMs) return [dayStart, dayEnd];
    const half = (zoomHours * 3600 * 1000) / 2;
    let start = Math.max(dayStart, playheadMs - half);
    let end = start + zoomHours * 3600 * 1000;
    if (end > dayEnd) {
      end = dayEnd;
      start = Math.max(dayStart, end - zoomHours * 3600 * 1000);
    }
    return [start, end];
  }, [dateStr, zoomHours, playheadMs]);

  const handleSeek = (tsMs) => {
    const [, dayEnd] = dayBoundsMs(dateStr);
    const resolved = resolvePlayRangeForTs(timeline?.bands, tsMs, dayEnd);
    setPlayerError(null);
    setForceFlacRetry(false);
    if (!resolved) {
      setPlayheadMs(tsMs);
      setPlayRange(null);
      return;
    }
    setPlayheadMs(resolved.from);
    if (selectedCamId) {
      replaceRouteQuery({
        cam: selectedCamId,
        ts: Math.round(resolved.from),
        stream: overrideStream || null,
      });
    }

    if (
      playRange &&
      resolved.from >= playRange.from &&
      resolved.from <= playRange.to - 2_000 &&
      videoRef.current &&
      videoRef.current.readyState >= 1
    ) {
      const rawDur = videoRef.current.duration;
      const maxSec =
        Number.isFinite(rawDur) && rawDur > 0 ? rawDur : (playRange.to - playRange.from) / 1000;
      const targetSec = Math.max(0, (resolved.from - playRange.from) / 1000);
      if (targetSec < maxSec - 0.5) {
        videoRef.current.currentTime = targetSec;
        videoRef.current.play?.().catch(() => {});
        return;
      }
    }

    setPlayRange(resolved);
    setFromClock(msToTimeInput(resolved.from));
    setToClock(msToTimeInput(resolved.to));
  };

  const nextEvent = useMemo(() => {
    const events = timeline?.events;
    if (!Array.isArray(events) || events.length === 0) return null;
    const cur = playheadMs || 0;
    const sorted = [...events].sort((a, b) => (a.start_time_ms || 0) - (b.start_time_ms || 0));
    return sorted.find((ev) => (ev.start_time_ms || 0) > cur + 1000) || null;
  }, [timeline?.events, playheadMs]);

  const handleSkipSeconds = (deltaSec) => {
    if (!playRange) return;
    const vid = videoRef.current;
    if (vid && vid.readyState >= 1) {
      const rawDur = vid.duration;
      const maxSec =
        Number.isFinite(rawDur) && rawDur > 0 ? rawDur : (playRange.to - playRange.from) / 1000;
      const nextSec = vid.currentTime + deltaSec;
      if (nextSec >= 0 && nextSec < maxSec - 0.5) {
        vid.currentTime = nextSec;
        setPlayheadMs(playRange.from + Math.round(nextSec * 1000));
        syncWavAudio(vid, 'seek');
        return;
      }
    }
    const baseMs = playheadMs ?? playRange.from;
    handleSeek(baseMs + deltaSec * 1000);
  };

  const handleJumpNextEvent = () => {
    if (!nextEvent) {
      pushToast(t('noMoreEventsToday'), 'info');
      return;
    }
    handleSeek(nextEvent.start_time_ms);
  };

  const handleVideoEnded = () => {
    if (!playRange || !timeline?.bands?.length) return;
    const rawDurSec = videoRef.current?.duration;
    const playedMs =
      Number.isFinite(rawDurSec) && rawDurSec > 0
        ? Math.max(1_000, Math.round(rawDurSec * 1000))
        : Math.max(1_000, playRange.to - playRange.from);
    const nextStart = playRange.from + playedMs + 250;
    const nextBand = timeline.bands.find((b) => b.end_ms > nextStart + 500);
    if (!nextBand) return;
    const [, dayEnd] = dayBoundsMs(dateStr);
    const startTs = Math.max(nextStart, nextBand.start_ms);
    const nextRange = resolvePlayRangeForTs([nextBand], startTs, dayEnd);
    if (!nextRange || nextRange.from <= playRange.from) return;
    setPlayerError(null);
    setForceFlacRetry(false);
    setPlayheadMs(nextRange.from);
    setPlayRange(nextRange);
    setFromClock(msToTimeInput(nextRange.from));
    setToClock(msToTimeInput(nextRange.to));
  };

  const activeSegment = useMemo(() => {
    if (!timeline?.segments?.length || !playRange) return null;
    return (
      timeline.segments.find(
        (s) => s.end_time_ms >= playRange.from && s.start_time_ms <= playRange.to,
      ) || timeline.segments[0]
    );
  }, [timeline, playRange]);

  const activeSegmentCodec = useMemo(() => {
    if (activeSegment?.video_codec) return activeSegment.video_codec;
    return (
      timeline?.video_codec ||
      selectedCam?.runtime?.video_codec ||
      selectedCam?.video_codec ||
      null
    );
  }, [activeSegment, timeline, selectedCam]);

  const activeSegmentDims = useMemo(
    () => ({
      width: activeSegment?.width || 1920,
      height: activeSegment?.height || 1080,
    }),
    [activeSegment],
  );

  const hevcMayBeUnsupported = useMemo(() => {
    if (!activeSegmentCodec) return false;
    const norm = String(activeSegmentCodec).toLowerCase();
    if (norm !== 'h265' && norm !== 'hevc') return false;
    return !canPlayHevcVideo(activeSegmentDims.width, activeSegmentDims.height);
  }, [activeSegmentCodec, activeSegmentDims]);

  const activeSegmentAudioCodec = useMemo(() => {
    if (activeSegment) return activeSegment.audio_codec || null;
    return (
      timeline?.audio_codec ||
      selectedCam?.runtime?.audio_codec ||
      selectedCam?.audio_codec ||
      null
    );
  }, [activeSegment, timeline, selectedCam]);

  const useWavAudioFallback =
    !forceFlacRetry && !flacMp4Supported && isG711AudioCodec(activeSegmentAudioCodec);

  const syncWavAudio = (el, action) => {
    if (!useWavAudioFallback) return;
    syncCompanionAudio(wavAudioRef.current, el, action, speed);
  };

  const exportFromMs = applyClockOnDay(dateStr, fromClock);
  const exportToMs = Math.max(exportFromMs + 1000, applyClockOnDay(dateStr, toClock));
  const streamQs = `&stream=${encodeURIComponent(activeStream)}`;
  const playVideoUrl = playRange
    ? `/api/v1/recordings/${selectedCamId}/play.mp4?from=${playRange.from}&to=${playRange.to}${streamQs}&mse=1${useWavAudioFallback ? '&audio=strip' : ''}`
    : '';
  latestVideoUrlRef.current = playVideoUrl;
  const playWavUrl =
    playRange && useWavAudioFallback
      ? `/api/v1/recordings/${selectedCamId}/audio.wav?from=${playRange.from}&to=${playRange.to}${streamQs}`
      : '';

  const handleVideoError = async (e) => {
    if (useWavAudioFallback && !forceFlacRetry) {
      setForceFlacRetry(true);
      return;
    }
    const code = e.currentTarget?.error?.code;
    const failedUrl = playVideoUrl;
    const msg = await probePlaybackVideoError({
      failedUrl,
      errorCode: code,
      hevcMayBeUnsupported,
      isCurrentUrl: () => latestVideoUrlRef.current === failedUrl,
      translate: t,
    });
    if (msg) {
      setPlayerError(msg);
    }
  };

  const revokeShare = async (id) => {
    try {
      await apiRequest(`/api/v1/share/${id}`, { method: 'DELETE' });
      setShareLinks((prev) => prev.filter((item) => item.id !== id));
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  return (
    <div class="space-y-4">
      <div class="flex flex-col md:flex-row md:items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white flex items-center gap-2">
            {t('timelineTitle')} <HelpHint titleKey="helpPlaybackTitle" bodyKey="helpPlaybackBody" />
          </h1>
          <p class="text-xs text-slate-500 dark:text-slate-400">
            {t('timelineSubtitle')}
          </p>
        </div>

        <div class="w-full md:w-auto flex flex-wrap items-center gap-2">
          <select
            id="playback-camera"
            name="camera_id"
            aria-label={t('selectCameraFirst')}
            value={selectedCamId}
            onChange={(e) => {
              const nextCam = e.target.value;
              setSelectedCamId(nextCam);
              setOverrideStream('');
              setEffectiveStream('');
              setPlayerError(null);
              setForceFlacRetry(false);
              replaceRouteQuery({ cam: nextCam, ts: null, stream: null });
            }}
            class="h-9 flex-1 sm:flex-initial min-w-[130px] px-3 rounded-xl text-xs border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] text-slate-900 dark:text-white"
          >
            {cameras.map((c) => (
              <option key={c.id} value={String(c.id)}>
                {c.name}
              </option>
            ))}
          </select>

          <input
            id="playback-date"
            name="playback_date"
            aria-label={t('dateLabel')}
            type="date"
            value={dateStr}
            onInput={(e) => handleDateChange(e.target.value)}
            onChange={(e) => handleDateChange(e.target.value)}
            class="h-9 flex-1 sm:flex-initial min-w-[130px] px-3 rounded-xl text-xs border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] text-slate-900 dark:text-white tabular-nums"
          />

          <button
            type="button"
            onClick={() => {
              navigate(selectedCamId ? `/live?cam=${selectedCamId}` : '/live');
            }}
            class="h-9 px-3 rounded-xl text-xs font-semibold border border-emerald-600 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 cursor-pointer shrink-0"
          >
            {t('jumpLiveBtn')}
          </button>
        </div>
      </div>

      {loadError && (
        <div
          role="alert"
          class="p-4 rounded-2xl border border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-200 flex flex-wrap items-center justify-between gap-2 text-xs font-medium"
        >
          <span>{loadError}</span>
          <button
            type="button"
            onClick={loadInitialCameras}
            class="h-8 px-3 rounded-lg bg-rose-600 text-white font-semibold hover:bg-rose-700 cursor-pointer"
          >
            {t('retryBtn')}
          </button>
        </div>
      )}

      <div class="relative rounded-2xl overflow-hidden bg-black border border-slate-200 dark:border-emerald-950/60 shadow-sm">
        {playRange && selectedCamId ? (
          <>
            <video
              key={`${selectedCamId}-${activeStream}-${playRange.from}-${playRange.to}-${useWavAudioFallback ? 'wav' : 'flac'}`}
              ref={videoRef}
              src={playVideoUrl}
              controls
              playsInline
              onLoadedMetadata={(e) => {
                const normCodec = String(activeSegmentCodec || '').toLowerCase();
                if (
                  (normCodec === 'h265' || normCodec === 'hevc') &&
                  e.currentTarget.videoWidth === 0
                ) {
                  setPlayerError(t('playbackHevcUnsupportedHint'));
                } else {
                  setPlayerError(null);
                }
                attemptUnmutedPlay(e.currentTarget);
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
              onEnded={handleVideoEnded}
              onError={handleVideoError}
              onTimeUpdate={(e) => {
                if (playRange) {
                  setPlayheadMs(playRange.from + Math.round(e.currentTarget.currentTime * 1000));
                }
              }}
              class="w-full max-h-[52vh] bg-black"
            />
            {useWavAudioFallback && playWavUrl && (
              <audio ref={wavAudioRef} src={playWavUrl} preload="auto" class="hidden" />
            )}
            {autoplayMuted && (
              <button
                type="button"
                onClick={handleUnmuteClick}
                class="absolute top-3 right-3 px-3 py-1.5 rounded-full bg-emerald-600/95 hover:bg-emerald-500 text-white text-xs font-semibold shadow-lg cursor-pointer transition"
              >
                🔊 {t('tapToUnmuteAudio')}
              </button>
            )}
            {(playerError || hevcMayBeUnsupported) && (
              <div class="px-3 py-2 bg-amber-500/15 border-t border-amber-500/30 text-amber-200 text-xs flex flex-wrap items-center justify-between gap-2">
                <span>{playerError || t('playbackHevcUnsupportedHint')}</span>
                <a
                  href={`/api/v1/recordings/${selectedCamId}/export.mp4?from=${playRange.from}&to=${playRange.to}${streamQs}&format=mp4`}
                  class="px-2.5 py-1 rounded-lg bg-amber-500/25 hover:bg-amber-500/40 text-amber-100 font-semibold"
                >
                  ⬇ {t('exportStandardMp4Btn')}
                </a>
              </div>
            )}
          </>
        ) : (
          <div class="h-56 flex items-center justify-center text-sm text-slate-400">
            {loading ? t('loadingLabel') : t('noPlaybackData')}
          </div>
        )}
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
        <div class="flex flex-wrap items-center gap-3 text-slate-600 dark:text-slate-300">
          <span class="inline-flex items-center gap-1.5">
            <span class="w-2.5 h-2.5 rounded-sm bg-emerald-500" /> {t('continuousBand')}
          </span>
          <span class="inline-flex items-center gap-1.5">
            <span class="w-2.5 h-2.5 rounded-sm bg-amber-500" /> {t('eventBand')}
          </span>
          <span class="inline-flex items-center gap-1.5">
            <span class="w-2.5 h-2.5 rounded-sm bg-violet-500" /> {t('pinnedBand')}
          </span>
          <span class="inline-flex items-center gap-1.5">
            <span class="w-2.5 h-2.5 rounded-sm bg-orange-500" /> {t('recoveredBand')}
          </span>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <div class="inline-flex items-center rounded-lg border border-slate-200 dark:border-emerald-950/60 overflow-hidden bg-white dark:bg-[#111a15]">
            <button
              type="button"
              disabled={!playRange}
              onClick={() => handleSkipSeconds(-10)}
              class="inline-flex items-center gap-1 px-2.5 py-1 text-xs font-semibold text-slate-700 dark:text-slate-200 hover:bg-slate-100 dark:hover:bg-white/10 disabled:opacity-40 cursor-pointer disabled:cursor-not-allowed"
            >
              <RotateCcw class="w-3.5 h-3.5" />
              <span>{t('skipBack10s')}</span>
            </button>
            <button
              type="button"
              disabled={!playRange}
              onClick={() => handleSkipSeconds(10)}
              class="inline-flex items-center gap-1 px-2.5 py-1 text-xs font-semibold text-slate-700 dark:text-slate-200 border-l border-slate-200 dark:border-emerald-950/60 hover:bg-slate-100 dark:hover:bg-white/10 disabled:opacity-40 cursor-pointer disabled:cursor-not-allowed"
            >
              <span>{t('skipForward10s')}</span>
              <RotateCw class="w-3.5 h-3.5" />
            </button>
          </div>

          <button
            type="button"
            disabled={!playRange || !nextEvent}
            title={!nextEvent ? t('noMoreEventsToday') : t('nextEventBtn')}
            onClick={handleJumpNextEvent}
            class="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg text-xs font-semibold border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-200 hover:bg-amber-500/20 disabled:opacity-40 cursor-pointer disabled:cursor-not-allowed"
          >
            <SkipForward class="w-3.5 h-3.5 shrink-0" />
            <span>{t('nextEventBtn')}</span>
          </button>

          <div class="inline-flex rounded-lg border border-slate-200 dark:border-emerald-950/60 overflow-hidden bg-white dark:bg-[#111a15]">
            {[1, 6, 24].map((zh) => (
              <button
                key={zh}
                type="button"
                aria-pressed={zoomHours === zh}
                onClick={() => setZoomHours(zh)}
                class={`px-2.5 py-1 text-xs font-semibold cursor-pointer ${
                  zoomHours === zh
                    ? 'bg-emerald-600 text-white'
                    : 'text-slate-600 dark:text-slate-300'
                }`}
              >
                {zh}h
              </button>
            ))}
          </div>

          <div class="inline-flex rounded-lg border border-slate-200 dark:border-emerald-950/60 overflow-hidden bg-white dark:bg-[#111a15]">
            {[0.5, 1, 2, 4].map((spd) => (
              <button
                key={spd}
                type="button"
                aria-pressed={speed === spd}
                onClick={() => setSpeed(spd)}
                class={`px-2 py-1 text-xs font-semibold cursor-pointer ${
                  speed === spd
                    ? 'bg-emerald-600 text-white'
                    : 'text-slate-600 dark:text-slate-300'
                }`}
              >
                {spd}x
              </button>
            ))}
          </div>
        </div>
      </div>

      <TimelineScrubber
        fromMs={viewFromMs}
        toMs={viewToMs}
        bands={timeline?.bands || []}
        events={timeline?.events || []}
        playheadMs={playheadMs || viewFromMs}
        onSeek={handleSeek}
      />

      <div class="p-4 sm:p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] flex flex-col sm:flex-row sm:items-end justify-between gap-3">
        <div class="grid grid-cols-2 sm:flex sm:items-end gap-3 w-full sm:w-auto">
          <label htmlFor="playback-export-from" class="text-xs text-slate-600 dark:text-slate-300 space-y-1 min-w-0">
            <span class="block font-medium">{t('exportStartLabel')}</span>
            <input
              id="playback-export-from"
              name="export_from"
              type="time"
              step="1"
              value={fromClock}
              onInput={(e) => setFromClock(e.target.value)}
              class="w-full sm:w-auto h-9 px-2.5 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono text-xs tabular-nums"
            />
          </label>
          <label htmlFor="playback-export-to" class="text-xs text-slate-600 dark:text-slate-300 space-y-1 min-w-0">
            <span class="block font-medium">{t('exportEndLabel')}</span>
            <input
              id="playback-export-to"
              name="export_to"
              type="time"
              step="1"
              value={toClock}
              onInput={(e) => setToClock(e.target.value)}
              class="w-full sm:w-auto h-9 px-2.5 rounded-xl border border-slate-200 dark:border-emerald-950/60 bg-slate-50 dark:bg-[#0c1510] text-slate-900 dark:text-white font-mono text-xs tabular-nums"
            />
          </label>
        </div>

        <div class="flex flex-wrap items-center gap-2 w-full sm:w-auto">
          {selectedCamId ? (
            <a
              href={`/api/v1/recordings/${selectedCamId}/export.mp4?from=${exportFromMs}&to=${exportToMs}${streamQs}&format=mp4`}
              class="h-9 flex-1 sm:flex-initial inline-flex items-center justify-center px-4 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-500 shadow-sm transition"
            >
              ⬇ {t('exportStandardMp4Btn')}
            </a>
          ) : (
            <button
              type="button"
              disabled
              class="h-9 flex-1 sm:flex-initial inline-flex items-center justify-center px-4 rounded-xl text-xs font-semibold bg-emerald-600 text-white opacity-40"
            >
              ⬇ {t('exportStandardMp4Btn')}
            </button>
          )}
          <button
            type="button"
            disabled={!selectedCamId}
            onClick={() => setShowShareModal(true)}
            class="h-9 flex-1 sm:flex-initial inline-flex items-center justify-center px-3.5 rounded-xl text-xs font-semibold bg-slate-900 dark:bg-emerald-800 text-white hover:opacity-90 disabled:opacity-40 transition cursor-pointer"
          >
            🔗 {t('shareLinkBtn')}
          </button>
          {selectedCamId ? (
            <a
              href={`/api/v1/recordings/${selectedCamId}/export.mp4?from=${exportFromMs}&to=${exportToMs}${streamQs}&format=fmp4`}
              class="h-8 inline-flex items-center justify-center px-2.5 rounded-lg text-[11px] font-medium border border-slate-300 dark:border-slate-700 text-slate-600 dark:text-slate-400 hover:bg-slate-100 dark:hover:bg-white/5 transition"
            >
              {t('exportFmp4Btn')}
            </a>
          ) : (
            <button
              type="button"
              disabled
              class="h-8 inline-flex items-center justify-center px-2.5 rounded-lg text-[11px] font-medium border border-slate-300 dark:border-slate-700 text-slate-600 dark:text-slate-400 opacity-40"
            >
              {t('exportFmp4Btn')}
            </button>
          )}
        </div>
      </div>

      {shareLinks.length > 0 && (
        <div class="p-4 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-2">
          <div class="text-xs font-semibold text-slate-500 dark:text-slate-400">
            {t('shareLinkBtn')} ({shareLinks.length})
          </div>
          <div class="space-y-2">
            {shareLinks.map((link) => (
              <div
                key={link.id}
                class="flex flex-wrap items-center justify-between gap-2 text-xs p-2.5 rounded-xl bg-slate-50 dark:bg-black/25"
              >
                <div class="min-w-0">
                  <span class="font-semibold text-slate-900 dark:text-white">
                    {link.camera_name || t('cameraNumberLabel', { id: link.camera_id })}
                  </span>
                  <span class="text-slate-500 ml-2">
                    {formatDateTimeMs(link.start_time_ms, locale.value)} →{' '}
                    {formatDateTimeMs(link.end_time_ms, locale.value)}
                  </span>
                  {link.has_password && <span class="ml-2">🔒</span>}
                </div>
                <button
                  type="button"
                  onClick={() => revokeShare(link.id)}
                  class="px-2.5 py-1 rounded bg-rose-500/10 text-rose-600 dark:text-rose-400 font-semibold hover:bg-rose-500/20 cursor-pointer"
                >
                  {t('shareRevokeBtn')}
                </button>
              </div>
            ))}
          </div>
        </div>
      )}

      {showShareModal && selectedCamId && (
        <LazyView
          loader={loadShareLinkModal}
          exportName="ShareLinkModal"
          fallback={null}
          componentProps={{
            cameraId: selectedCamId,
            cameraName: selectedCam?.name || t('cameraNumberLabel', { id: selectedCamId }),
            fromMs: exportFromMs,
            toMs: exportToMs,
            onClose: () => setShowShareModal(false),
            onCreated: () => loadShareLinks(),
          }}
        />
      )}
    </div>
  );
}
