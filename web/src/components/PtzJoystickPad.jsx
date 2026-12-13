import { useEffect, useState } from 'preact/hooks';
import {
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  Bookmark,
  Plus,
  Square,
  Trash2,
  X,
  ZoomIn,
  ZoomOut,
} from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { pushToast, t } from '../state/appStore.js';

export function PtzJoystickPad({ camera, onClose }) {
  const [presets, setPresets] = useState([]);
  const [newName, setNewName] = useState('');
  const [busy, setBusy] = useState(false);

  const loadPresets = async () => {
    try {
      const list = await apiRequest(`/api/v1/cameras/${camera.id}/ptz/presets`);
      setPresets(list || []);
    } catch {
      setPresets([]);
    }
  };

  useEffect(() => {
    loadPresets();
  }, [camera.id]);

  useEffect(() => {
    if (!onClose) return undefined;
    const onKeyDown = (e) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [onClose]);

  const sendMove = async (pan, tilt, zoom = 0) => {
    try {
      await apiRequest(`/api/v1/cameras/${camera.id}/ptz/move`, {
        method: 'POST',
        body: { pan, tilt, zoom },
      });
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const sendStop = async () => {
    try {
      await apiRequest(`/api/v1/cameras/${camera.id}/ptz/stop`, {
        method: 'POST',
        body: {},
      });
    } catch {
      // ignore stop race errors
    }
  };

  const handleGoto = async (token) => {
    try {
      await apiRequest(`/api/v1/cameras/${camera.id}/ptz/goto`, {
        method: 'POST',
        body: { preset_token: token },
      });
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleSavePreset = async (e) => {
    e.preventDefault();
    if (!newName.trim()) return;
    setBusy(true);
    try {
      await apiRequest(`/api/v1/cameras/${camera.id}/ptz/presets`, {
        method: 'POST',
        body: { name: newName.trim() },
      });
      setNewName('');
      await loadPresets();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setBusy(false);
    }
  };

  const handleDeletePreset = async (token) => {
    try {
      await apiRequest(`/api/v1/cameras/${camera.id}/ptz/presets/${encodeURIComponent(token)}`, {
        method: 'DELETE',
      });
      await loadPresets();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const holdBtn = (pan, tilt, zoom, Icon, label) => (
    <button
      type="button"
      title={label}
      aria-label={label}
      onPointerDown={() => sendMove(pan, tilt, zoom)}
      onPointerUp={sendStop}
      onPointerLeave={sendStop}
      onPointerCancel={sendStop}
      class="p-2.5 rounded-xl border border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-white/5 hover:bg-brand-500 hover:text-white active:scale-95 transition flex items-center justify-center cursor-pointer select-none"
    >
      <Icon class="w-4 h-4" />
    </button>
  );

  return (
    <div class="p-3 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] shadow-lg space-y-3 text-xs">
      <div class="flex items-center justify-between gap-2">
        <div class="font-bold text-slate-900 dark:text-white truncate">
          {t.value('ptzTitle')} • {camera.name}
        </div>
        {onClose && (
          <button
            type="button"
            onClick={onClose}
            aria-label={t.value('close')}
            class="p-1 rounded hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
          >
            <X class="w-3.5 h-3.5" />
          </button>
        )}
      </div>

      <div class="flex flex-wrap items-center gap-4">
        <div class="grid grid-cols-3 gap-1.5 w-32 shrink-0">
          <div />
          {holdBtn(0, 0.5, 0, ArrowUp, t.value('ptzTiltUp'))}
          <div />
          {holdBtn(-0.5, 0, 0, ArrowLeft, t.value('ptzPanLeft'))}
          <button
            type="button"
            title={t.value('ptzStopBtn')}
            aria-label={t.value('ptzStopBtn')}
            onClick={sendStop}
            class="p-2.5 rounded-xl bg-rose-500/15 text-rose-600 dark:text-rose-300 hover:bg-rose-500 hover:text-white flex items-center justify-center cursor-pointer"
          >
            <Square class="w-3.5 h-3.5" />
          </button>
          {holdBtn(0.5, 0, 0, ArrowRight, t.value('ptzPanRight'))}
          <div />
          {holdBtn(0, -0.5, 0, ArrowDown, t.value('ptzTiltDown'))}
          <div />
        </div>

        <div class="flex flex-col gap-1.5">
          {holdBtn(0, 0, 0.5, ZoomIn, t.value('ptzZoomIn'))}
          {holdBtn(0, 0, -0.5, ZoomOut, t.value('ptzZoomOut'))}
        </div>

        <div class="flex-1 min-w-[180px] space-y-2">
          <div class="font-semibold text-slate-600 dark:text-slate-300 flex items-center gap-1">
            <Bookmark class="w-3.5 h-3.5" />
            <span>{t.value('ptzPresetsLabel')}</span>
          </div>
          <div class="flex flex-wrap gap-1.5">
            {presets.map((p) => (
              <div
                key={p.token}
                class="inline-flex items-center rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden"
              >
                <button
                  type="button"
                  onClick={() => handleGoto(p.token)}
                  class="px-2 py-1 hover:bg-brand-500 hover:text-white cursor-pointer"
                >
                  {p.name}
                </button>
                <button
                  type="button"
                  onClick={() => handleDeletePreset(p.token)}
                  aria-label={`${t.value('deleteBtn')} ${p.name}`}
                  class="px-1.5 py-1 text-rose-500 hover:bg-rose-500/15 cursor-pointer"
                >
                  <Trash2 class="w-3 h-3" />
                </button>
              </div>
            ))}
          </div>
          <form onSubmit={handleSavePreset} class="flex flex-wrap sm:flex-nowrap gap-1.5 min-w-0">
            <input
              id="ptz-preset-name"
              name="preset_name"
              aria-label={t.value('ptzPresetPlaceholder')}
              type="text"
              maxLength={32}
              value={newName}
              onInput={(e) => setNewName(e.target.value)}
              placeholder={t.value('ptzPresetPlaceholder')}
              class="flex-1 min-w-0 h-8 px-2.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e]"
            />
            <button
              type="submit"
              disabled={busy}
              class="h-8 inline-flex items-center gap-1 px-2.5 rounded-lg bg-brand-500 text-white font-semibold hover:bg-brand-600 disabled:opacity-50 shrink-0 cursor-pointer"
            >
              <Plus class="w-3.5 h-3.5" />
              <span>{t.value('ptzSavePresetBtn')}</span>
            </button>
          </form>
        </div>
      </div>
    </div>
  );
}
