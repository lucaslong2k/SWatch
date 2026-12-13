import { useEffect, useRef, useState } from 'preact/hooks';
import { BellOff, Home, Moon, Shield } from 'lucide-preact';
import { alertModeState, authUser, pushToast, refreshAlertMode, t } from '../state/appStore.js';
import { apiRequest } from '../utils/apiClient.js';

function formatCountdown(secs) {
  const s = Math.max(0, Math.floor(secs));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const rem = s % 60;
  if (h > 0) return `${h}:${String(m).padStart(2, '0')}:${String(rem).padStart(2, '0')}`;
  return `${String(m).padStart(2, '0')}:${String(rem).padStart(2, '0')}`;
}

export function AlertModeSnoozeBar() {
  const [menuOpen, setMenuOpen] = useState(false);
  const [nowMs, setNowMs] = useState(Date.now());
  const menuContainerRef = useRef(null);
  const role = authUser.value?.user?.role;
  const canControl = role === 'admin' || role === 'operator';
  const cur = alertModeState.value || {};

  useEffect(() => {
    refreshAlertMode();
  }, []);

  const snoozedUntil = cur.alerts_snoozed_until_ms || 0;
  const remainingSecs = snoozedUntil > nowMs ? Math.ceil((snoozedUntil - nowMs) / 1000) : 0;
  const isSnoozed = remainingSecs > 0;

  useEffect(() => {
    if (!snoozedUntil || snoozedUntil <= Date.now()) return undefined;
    setNowMs(Date.now());
    const tick = () => {
      if (typeof document === 'undefined' || !document.hidden) {
        setNowMs(Date.now());
      }
    };
    const timer = setInterval(tick, 1000);
    const onVisible = () => {
      if (typeof document === 'undefined' || !document.hidden) {
        setNowMs(Date.now());
      }
    };
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onVisible);
    }
    return () => {
      clearInterval(timer);
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', onVisible);
      }
    };
  }, [snoozedUntil]);

  useEffect(() => {
    if (!menuOpen) return undefined;
    const onKeyDown = (e) => {
      if (e.key === 'Escape') setMenuOpen(false);
    };
    const onPointerDown = (e) => {
      if (menuContainerRef.current && !menuContainerRef.current.contains(e.target)) {
        setMenuOpen(false);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('pointerdown', onPointerDown);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('pointerdown', onPointerDown);
    };
  }, [menuOpen]);

  const setMode = async (mode) => {
    if (!canControl) return;
    try {
      alertModeState.value = await apiRequest('/api/v1/system/alert-mode', {
        method: 'PUT',
        body: { alert_mode: mode },
      });
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const applySnooze = async (durationMinutes) => {
    setMenuOpen(false);
    if (!canControl) return;
    try {
      alertModeState.value = await apiRequest('/api/v1/system/alerts/snooze', {
        method: 'POST',
        body: { duration_minutes: durationMinutes },
      });
      setNowMs(Date.now());
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const modes = [
    { id: 'home', label: t.value('alertModeHome'), Icon: Home },
    { id: 'away', label: t.value('alertModeAway'), Icon: Shield },
    { id: 'night', label: t.value('alertModeNight'), Icon: Moon },
  ];

  return (
    <div class="flex items-center gap-1 sm:gap-1.5 relative">
      <div class="h-9 inline-flex items-center rounded-lg border border-slate-200 dark:border-slate-800 bg-slate-50 dark:bg-white/5 p-0.5">
        {modes.map(({ id, label, Icon }) => {
          const active = (cur.alert_mode || 'away') === id;
          return (
            <button
              key={id}
              type="button"
              disabled={!canControl}
              onClick={() => setMode(id)}
              title={label}
              aria-label={label}
              aria-pressed={active}
              class={`h-full inline-flex items-center gap-1 px-1.5 sm:px-2 rounded-md text-[11px] font-semibold transition-colors ${
                active
                  ? 'bg-brand-500 text-white shadow-sm'
                  : 'text-slate-600 dark:text-slate-300 hover:bg-white/70 dark:hover:bg-white/10'
              } ${!canControl ? 'opacity-70 cursor-default' : 'cursor-pointer'}`}
            >
              <Icon class="w-3 h-3 shrink-0" />
              <span class="hidden sm:inline">{label}</span>
            </button>
          );
        })}
      </div>

      {isSnoozed ? (
        <button
          type="button"
          disabled={!canControl}
          onClick={() => applySnooze(0)}
          title={t.value('snoozeCancel')}
          aria-label={t.value('snoozeCancel')}
          class="h-9 inline-flex items-center gap-1 px-2 sm:px-2.5 rounded-lg text-[11px] font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/40 hover:bg-amber-500/25 cursor-pointer"
        >
          <BellOff class="w-3.5 h-3.5 shrink-0" />
          <span class="hidden md:inline">{t.value('snoozeActivePrefix')}</span>
          <span class="font-mono tabular-nums">{formatCountdown(remainingSecs)}</span>
          <span class="ml-0.5 text-[10px] opacity-75">✕</span>
        </button>
      ) : (
        <div class="relative" ref={menuContainerRef}>
          <button
            type="button"
            disabled={!canControl}
            onClick={() => setMenuOpen((o) => !o)}
            title={t.value('snoozeBtn')}
            aria-label={t.value('snoozeBtn')}
            aria-expanded={menuOpen}
            aria-haspopup="menu"
            class="h-9 inline-flex items-center gap-1 px-2 sm:px-2.5 rounded-lg text-[11px] font-semibold border border-slate-200 dark:border-slate-800 bg-slate-50 dark:bg-white/5 text-slate-700 dark:text-slate-200 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
          >
            <BellOff class="w-3.5 h-3.5 shrink-0" />
            <span class="hidden sm:inline">{t.value('snoozeBtn')}</span>
          </button>
          {menuOpen && (
            <div
              role="menu"
              class="absolute right-0 mt-1.5 w-32 rounded-xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-xl py-1 z-50"
            >
              {[
                { mins: 15, label: t.value('snooze15m') },
                { mins: 30, label: t.value('snooze30m') },
                { mins: 60, label: t.value('snooze1h') },
                { mins: 120, label: t.value('snooze2h') },
              ].map((opt) => (
                <button
                  key={opt.mins}
                  type="button"
                  role="menuitem"
                  onClick={() => applySnooze(opt.mins)}
                  class="w-full text-left px-3 py-1.5 text-xs text-slate-700 dark:text-slate-200 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                >
                  {opt.label}
                </button>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
