import { useEffect, useState } from 'preact/hooks';
import { X, Plus, Trash2 } from 'lucide-preact';
import { t } from '../state/appStore.js';
import { isValidHhmmRange } from '../utils/validators.js';

const DAYS = ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];

export function ScheduleGridEditor({ camera, onSave, onClose }) {
  let initial = {};
  try {
    initial = JSON.parse(camera.record_schedule_json || '{}') || {};
  } catch {
    initial = {};
  }

  const [recordMode, setRecordMode] = useState(camera.record_mode || 'always');
  const [sched, setSched] = useState(initial);
  const [error, setError] = useState('');

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === 'Escape') onClose?.();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [onClose]);

  const addSlot = (day) => {
    const existing = sched[day] || [];
    setSched({ ...sched, [day]: [...existing, '00:00-24:00'] });
  };

  const updateSlot = (day, idx, val) => {
    const list = [...(sched[day] || [])];
    list[idx] = val;
    setSched({ ...sched, [day]: list });
  };

  const removeSlot = (day, idx) => {
    const list = (sched[day] || []).filter((_, i) => i !== idx);
    const next = { ...sched };
    if (list.length === 0) {
      delete next[day];
    } else {
      next[day] = list;
    }
    setSched(next);
  };

  const handleSave = () => {
    for (const day of DAYS) {
      for (const slot of sched[day] || []) {
        if (!isValidHhmmRange(slot)) {
          setError(`${t.value(`day_${day}`)}: "${slot}" (HH:MM-HH:MM)`);
          return;
        }
      }
    }
    setError('');
    onSave(camera.id, recordMode, JSON.stringify(sched));
  };

  return (
    <div
      class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
      onClick={() => onClose?.()}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="schedule-modal-title"
        onClick={(e) => e.stopPropagation()}
        class="w-full max-w-2xl max-h-[90dvh] flex flex-col rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden"
      >
        <div class="flex items-center justify-between px-5 py-4 border-b border-slate-200 dark:border-slate-800 shrink-0">
          <h3 id="schedule-modal-title" class="font-bold text-base text-slate-900 dark:text-white truncate">
            {t.value('scheduleTitle')} — {camera.name}
          </h3>
          <button
            type="button"
            onClick={onClose}
            aria-label={t.value('close')}
            class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
          >
            <X class="w-4 h-4" />
          </button>
        </div>

        <div class="p-5 overflow-y-auto space-y-4">
          <div>
            <label htmlFor="sched-record-mode" class="block text-xs font-semibold mb-1.5 text-slate-600 dark:text-slate-300">
              {t.value('recordMode')}
            </label>
            <select
              id="sched-record-mode"
              name="record_mode"
              value={recordMode}
              onChange={(e) => setRecordMode(e.target.value)}
              class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
            >
              <option value="always">{t.value('modeAlways')}</option>
              <option value="events_only">{t.value('modeEvents')}</option>
              <option value="disabled">{t.value('modeDisabled')}</option>
            </select>
          </div>

          <div class="space-y-2">
            {DAYS.map((day) => {
              const slots = sched[day] || [];
              return (
                <div
                  key={day}
                  class="flex flex-col sm:flex-row sm:items-center justify-between gap-2 p-3 rounded-xl border border-slate-200 dark:border-slate-800 bg-slate-50/70 dark:bg-white/[0.02]"
                >
                  <div class="font-semibold text-xs uppercase w-14 text-slate-700 dark:text-slate-300">
                    {t.value(`day_${day}`)}
                  </div>
                  <div class="flex-1 flex flex-wrap gap-2">
                    {slots.map((slot, idx) => (
                      <div key={idx} class="inline-flex items-center gap-1">
                        <input
                          id={`sched-${day}-${idx}`}
                          name={`sched_${day}_${idx}`}
                          aria-label={t.value('scheduleSlotAria', {
                            day: t.value(`day_${day}`),
                            index: idx + 1,
                          })}
                          type="text"
                          value={slot}
                          onInput={(e) => updateSlot(day, idx, e.target.value)}
                          placeholder="08:00-18:00"
                          class="w-28 px-2 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e]"
                        />
                        <button
                          type="button"
                          onClick={() => removeSlot(day, idx)}
                          aria-label={t.value('deleteBtn')}
                          class="p-1 text-rose-500 hover:bg-rose-500/10 rounded cursor-pointer"
                        >
                          <Trash2 class="w-3.5 h-3.5" />
                        </button>
                      </div>
                    ))}
                  </div>
                  <button
                    type="button"
                    onClick={() => addSlot(day)}
                    class="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg text-xs font-medium bg-brand-500/10 text-brand-700 dark:text-brand-300 hover:bg-brand-500/20 self-start sm:self-auto"
                  >
                    <Plus class="w-3 h-3" />
                    <span>{t.value('addRange')}</span>
                  </button>
                </div>
              );
            })}
          </div>

          {error && (
            <div role="alert" class="text-xs text-rose-500 font-medium">
              {error}
            </div>
          )}
        </div>

        <div class="flex flex-wrap items-center justify-end gap-2 px-5 py-3.5 border-t border-slate-200 dark:border-slate-800 shrink-0">
          <button
            type="button"
            onClick={onClose}
            class="h-9 px-4 rounded-xl text-sm font-medium border border-slate-300 dark:border-slate-700 cursor-pointer"
          >
            {t.value('cancel')}
          </button>
          <button
            type="button"
            onClick={handleSave}
            class="h-9 px-4 rounded-xl text-sm font-semibold bg-brand-500 text-white hover:bg-brand-600 cursor-pointer"
          >
            {t.value('save')}
          </button>
        </div>
      </div>
    </div>
  );
}
