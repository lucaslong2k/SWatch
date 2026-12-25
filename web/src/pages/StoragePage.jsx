import { useEffect, useState } from 'preact/hooks';
import {
  AlertTriangle,
  Edit3,
  FolderOpen,
  HardDrive,
  Plus,
  RefreshCw,
  Star,
  Trash2,
  X,
} from 'lucide-preact';
import { STORAGE_PERMISSION_REQUIRED_CODE, apiRequest } from '../utils/apiClient.js';
import { formatBytes } from '../utils/formatters.js';
import { authUser, pushToast, refreshStorageVolumes, storageVolumes, t } from '../state/appStore.js';
import { DiskSafetyBar } from '../components/DiskSafetyBar.jsx';
import { StorageGrantBox } from '../components/StorageGrantBox.jsx';
import { StoragePickerPanel } from '../components/StoragePickerPanel.jsx';
import { ConfirmActionModal } from '../components/ConfirmActionModal.jsx';

const EMPTY_FORM = {
  name: '',
  mount_path: '',
  max_quota_gb: '0',
  reserved_free_gb: '5',
  min_free_percent: '10',
  retention_continuous_days: '7',
  retention_event_days: '30',
  is_default: true,
  apply_to_existing_cameras: true,
};

function inferVolumeName(pathStr) {
  const cleaned = (pathStr || '').trim().replace(/[\\/]+$/, '');
  if (!cleaned) return '';
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] || '';
}

export function StoragePage() {
  const isAdmin = authUser.value?.user?.role === 'admin';
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [modalVol, setModalVol] = useState(null);
  const [form, setForm] = useState(EMPTY_FORM);
  const [formError, setFormError] = useState('');
  const [formGrantCommand, setFormGrantCommand] = useState('');
  const [saving, setSaving] = useState(false);

  const [browserOpen, setBrowserOpen] = useState(false);
  const [selectedEntry, setSelectedEntry] = useState(null);

  const [defaultConfirmVol, setDefaultConfirmVol] = useState(null);
  const [defaultApplyCameras, setDefaultApplyCameras] = useState(true);
  const [defaultError, setDefaultError] = useState('');
  const [defaultGrantCommand, setDefaultGrantCommand] = useState('');
  const [settingDefault, setSettingDefault] = useState(false);
  const [confirmDeleteVol, setConfirmDeleteVol] = useState(null);
  const [deletingVol, setDeletingVol] = useState(false);

  const loadVolumes = async () => {
    setLoading(true);
    setLoadError('');
    try {
      await refreshStorageVolumes({ throwOnError: true, silent: true });
    } catch (err) {
      setLoadError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadVolumes();
  }, []);

  useEffect(() => {
    if (!defaultConfirmVol && !modalVol) return undefined;
    const onKeyDown = (e) => {
      if (e.key !== 'Escape') return;
      if (defaultConfirmVol && !settingDefault) {
        setDefaultConfirmVol(null);
      } else if (modalVol && !saving) {
        setModalVol(null);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [defaultConfirmVol, modalVol, settingDefault, saving]);

  const openCreate = () => {
    setForm(EMPTY_FORM);
    setFormError('');
    setFormGrantCommand('');
    setSelectedEntry(null);
    setBrowserOpen(true);
    setModalVol('new');
  };

  const openEdit = (vol) => {
    setForm({
      name: vol.name,
      mount_path: vol.mount_path,
      max_quota_gb: String(Math.round((vol.max_quota_bytes || 0) / 1073741824)),
      reserved_free_gb: String(Math.round((vol.reserved_free_bytes || 0) / 1073741824)),
      min_free_percent: String(vol.min_free_percent ?? 10),
      retention_continuous_days: String(vol.retention_continuous_days ?? 7),
      retention_event_days: String(vol.retention_event_days ?? 30),
      is_default: Boolean(vol.is_default),
      apply_to_existing_cameras: false,
    });
    setFormError('');
    setFormGrantCommand('');
    setSelectedEntry(null);
    setBrowserOpen(false);
    setModalVol(vol);
  };

  const selectMountEntry = (entry) => {
    const pickedPath = entry?.path || '';
    const suggestedName = entry?.device_label?.trim() || inferVolumeName(pickedPath);
    setForm((prev) => ({
      ...prev,
      mount_path: pickedPath,
      name: prev.name.trim() ? prev.name : suggestedName,
    }));
    setSelectedEntry(entry || null);
    setFormError('');
    setFormGrantCommand('');
  };

  const handleToggleBrowser = () => {
    setBrowserOpen((prev) => !prev);
  };

  const handleSave = async (e) => {
    e.preventDefault();
    setSaving(true);
    setFormError('');
    setFormGrantCommand('');
    try {
      const quotaBytes = Math.max(0, Number(form.max_quota_gb || 0)) * 1073741824;
      const reservedBytes = Math.max(0, Number(form.reserved_free_gb || 0)) * 1073741824;
      const payload = {
        name: form.name.trim(),
        max_quota_bytes: Math.round(quotaBytes),
        reserved_free_bytes: Math.round(reservedBytes),
        min_free_percent: Math.min(50, Math.max(5, Number(form.min_free_percent || 10))),
        retention_continuous_days: Math.max(1, Number(form.retention_continuous_days || 7)),
        retention_event_days: Math.max(1, Number(form.retention_event_days || 30)),
        is_default: Boolean(form.is_default),
      };
      if (modalVol === 'new') {
        const trimmedMountPath = form.mount_path.trim();
        const createBody = {
          ...payload,
          mount_path: trimmedMountPath,
          apply_to_existing_cameras: Boolean(form.is_default && form.apply_to_existing_cameras),
        };
        if (
          selectedEntry &&
          selectedEntry.path === trimmedMountPath &&
          typeof selectedEntry.dev_id === 'number'
        ) {
          createBody.expected_dev_id = selectedEntry.dev_id;
        }
        await apiRequest('/api/v1/storage/volumes', {
          method: 'POST',
          body: createBody,
        });
      } else {
        await apiRequest(`/api/v1/storage/volumes/${modalVol.id}`, {
          method: 'PUT',
          body: payload,
        });
      }
      setModalVol(null);
      pushToast(t.value('volumeSavedToast'), 'info');
      await loadVolumes();
    } catch (err) {
      if (err.code === STORAGE_PERMISSION_REQUIRED_CODE && err.grantCommand) {
        setFormGrantCommand(err.grantCommand);
      }
      setFormError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setSaving(false);
    }
  };

  const handlePrune = async (id) => {
    try {
      const res = await apiRequest(`/api/v1/storage/volumes/${id}/prune`, { method: 'POST' });
      pushToast(
        `${t.value('pruneNow')}: -${res.deleted_segments} (${formatBytes(res.freed_bytes)})`,
        res.paused_for_safety_floor || res.meta_missing ? 'error' : 'info',
      );
      await loadVolumes();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const openSetDefaultModal = (vol) => {
    setDefaultApplyCameras(true);
    setDefaultError('');
    setDefaultGrantCommand('');
    setDefaultConfirmVol(vol);
  };

  const handleConfirmSetDefault = async () => {
    if (!defaultConfirmVol) return;
    setSettingDefault(true);
    setDefaultError('');
    setDefaultGrantCommand('');
    try {
      await apiRequest(`/api/v1/storage/volumes/${defaultConfirmVol.id}/default`, {
        method: 'PUT',
        body: { apply_to_existing_cameras: Boolean(defaultApplyCameras) },
      });
      setDefaultConfirmVol(null);
      pushToast(t.value('setDefaultSuccessToast'), 'info');
      await loadVolumes();
    } catch (err) {
      if (err.code === STORAGE_PERMISSION_REQUIRED_CODE && err.grantCommand) {
        setDefaultGrantCommand(err.grantCommand);
      }
      setDefaultError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setSettingDefault(false);
    }
  };

  const handleDelete = async (vol) => {
    setDeletingVol(true);
    try {
      await apiRequest(`/api/v1/storage/volumes/${vol.id}`, { method: 'DELETE' });
      setConfirmDeleteVol(null);
      pushToast(t.value('volumeDeletedToast'), 'info');
      await loadVolumes();
    } catch (err) {
      pushToast(err.message, 'error');
    } finally {
      setDeletingVol(false);
    }
  };

  const volumes = storageVolumes.value || [];
  const activeEntry =
    modalVol === 'new' && selectedEntry && selectedEntry.path === form.mount_path.trim()
      ? selectedEntry
      : null;
  const activeFreePct =
    activeEntry && typeof activeEntry.free_percent === 'number' ? activeEntry.free_percent : 100;
  const activeNearFull = Boolean(
    activeEntry &&
      activeEntry.total_bytes > 0 &&
      (activeEntry.near_full ||
        activeFreePct < Number(form.min_free_percent || 10) ||
        activeEntry.free_bytes < Math.max(0, Number(form.reserved_free_gb || 0)) * 1073741824),
  );
  const activeOnOsDisk = Boolean(activeEntry?.on_os_disk);
  const activeReadOnly = Boolean(activeEntry && activeEntry.writable === false);

  return (
    <div class="space-y-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-2xl sm:text-[28px] font-extrabold text-slate-900 dark:text-white flex items-center gap-2">
            <HardDrive class="w-5 h-5 text-brand-500 shrink-0" />
            <span>{t.value('storagePageTitle')}</span>
          </h1>
          <p class="text-xs text-slate-500 dark:text-slate-400">{t.value('storagePageSubtitle')}</p>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={loadVolumes}
            class="h-9 inline-flex items-center gap-1.5 px-3 rounded-xl text-xs font-medium border border-slate-200 dark:border-slate-800 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
          >
            <RefreshCw class="w-3.5 h-3.5" />
            <span>{t.value('refresh')}</span>
          </button>
          {isAdmin && (
            <button
              type="button"
              onClick={openCreate}
              class="h-9 inline-flex items-center gap-1.5 px-3.5 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 cursor-pointer"
            >
              <Plus class="w-4 h-4" />
              <span>{t.value('addVolume')}</span>
            </button>
          )}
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
            onClick={loadVolumes}
            class="h-8 px-3 rounded-lg bg-rose-600 text-white font-semibold hover:bg-rose-700 cursor-pointer"
          >
            {t.value('retryBtn')}
          </button>
        </div>
      )}

      {loading && volumes.length === 0 ? (
        <div class="p-8 text-center text-sm text-slate-500">{t.value('loadingLabel')}</div>
      ) : volumes.length === 0 ? (
        <div class="p-8 sm:p-10 rounded-2xl border border-dashed border-slate-300 dark:border-slate-700 bg-white dark:bg-[#111a15] text-center space-y-3">
          <div class="w-11 h-11 mx-auto rounded-2xl bg-brand-500/10 text-brand-600 dark:text-brand-400 flex items-center justify-center">
            <HardDrive class="w-5 h-5" />
          </div>
          <div class="space-y-1 max-w-md mx-auto">
            <h2 class="text-sm font-bold text-slate-900 dark:text-white">{t.value('noStorageVolumes')}</h2>
            {isAdmin && (
              <p class="text-xs text-slate-500 dark:text-slate-400">{t.value('addFirstVolumeDesc')}</p>
            )}
          </div>
          {isAdmin && (
            <button
              type="button"
              onClick={openCreate}
              class="h-9 inline-flex items-center gap-1.5 px-4 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 cursor-pointer"
            >
              <Plus class="w-4 h-4" />
              <span>{t.value('addVolume')}</span>
            </button>
          )}
        </div>
      ) : (
        <div class="space-y-4">
          {volumes.map((vol) => (
            <div
              key={vol.id}
              class="p-4 sm:p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] space-y-3 min-w-0"
            >
              <DiskSafetyBar volume={vol} onPrune={handlePrune} isAdmin={isAdmin} />

              <div class="grid grid-cols-2 sm:grid-cols-4 gap-3 text-xs">
                <div class="p-3 rounded-xl bg-slate-50 dark:bg-white/[0.02] border border-slate-100 dark:border-slate-800/60 min-w-0 break-words">
                  <div class="text-slate-500">{t.value('retentionContinuousLabel')}</div>
                  <div class="font-bold text-slate-900 dark:text-white mt-0.5 tabular-nums">
                    {vol.retention_continuous_days}d
                  </div>
                </div>
                <div class="p-3 rounded-xl bg-slate-50 dark:bg-white/[0.02] border border-slate-100 dark:border-slate-800/60 min-w-0 break-words">
                  <div class="text-slate-500">{t.value('retentionEventLabel')}</div>
                  <div class="font-bold text-slate-900 dark:text-white mt-0.5 tabular-nums">
                    {vol.retention_event_days}d
                  </div>
                </div>
                <div class="p-3 rounded-xl bg-slate-50 dark:bg-white/[0.02] border border-slate-100 dark:border-slate-800/60 min-w-0 break-words">
                  <div class="text-slate-500">{t.value('storageQuotaLabel')}</div>
                  <div class="font-bold text-slate-900 dark:text-white mt-0.5 tabular-nums">
                    {vol.max_quota_bytes > 0 ? formatBytes(vol.max_quota_bytes) : '∞'}
                  </div>
                </div>
                <div class="p-3 rounded-xl bg-slate-50 dark:bg-white/[0.02] border border-slate-100 dark:border-slate-800/60 min-w-0 break-words">
                  <div class="text-slate-500">{t.value('segmentsStoredLabel')}</div>
                  <div class="font-bold text-slate-900 dark:text-white mt-0.5 tabular-nums">
                    {vol.segment_count ?? 0} ({formatBytes(vol.swatch_used_bytes || 0)})
                  </div>
                </div>
              </div>

              {isAdmin && (
                <div class="flex flex-wrap items-center gap-2 pt-2.5 border-t border-slate-100 dark:border-emerald-950/50">
                  {vol.is_default ? (
                    <span class="h-8 inline-flex items-center gap-1 px-2.5 rounded-lg text-xs font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300">
                      <Star class="w-3.5 h-3.5 fill-current" />
                      {t.value('defaultVolumeBadge')}
                    </span>
                  ) : (
                    <button
                      type="button"
                      onClick={() => openSetDefaultModal(vol)}
                      class="h-8 inline-flex items-center gap-1 px-3 rounded-lg text-xs font-medium border border-emerald-500/40 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 cursor-pointer"
                    >
                      <Star class="w-3.5 h-3.5" />
                      <span>{t.value('setDefaultVolume')}</span>
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => openEdit(vol)}
                    class="h-8 inline-flex items-center gap-1 px-3 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
                  >
                    <Edit3 class="w-3.5 h-3.5" />
                    <span>{t.value('editVolumeBtn')}</span>
                  </button>
                  {!vol.is_default && (
                    <button
                      type="button"
                      onClick={() => setConfirmDeleteVol(vol)}
                      class="h-8 inline-flex items-center gap-1 px-3 rounded-lg text-xs font-medium text-rose-600 dark:text-rose-400 hover:bg-rose-500/10 sm:ml-auto cursor-pointer"
                    >
                      <Trash2 class="w-3.5 h-3.5" />
                      <span>{t.value('deleteVolumeBtn')}</span>
                    </button>
                  )}
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {defaultConfirmVol && (
        <div
          class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
          onClick={() => {
            if (!settingDefault) setDefaultConfirmVol(null);
          }}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="storage-default-modal-title"
            onClick={(e) => e.stopPropagation()}
            class="w-full max-w-md max-h-[90dvh] flex flex-col rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden"
          >
            <div class="flex items-center justify-between px-5 py-4 border-b border-slate-200 dark:border-slate-800 shrink-0">
              <h3
                id="storage-default-modal-title"
                class="font-bold text-sm text-slate-900 dark:text-white flex items-center gap-2"
              >
                <Star class="w-4 h-4 text-emerald-500" />
                <span>{t.value('setDefaultConfirmTitle')}</span>
              </h3>
              <button
                type="button"
                disabled={settingDefault}
                aria-label={t.value('close')}
                onClick={() => setDefaultConfirmVol(null)}
                class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 disabled:opacity-50 cursor-pointer"
              >
                <X class="w-4 h-4" />
              </button>
            </div>
            <div class="p-5 overflow-y-auto space-y-4 text-xs">
              {defaultGrantCommand ? (
                <StorageGrantBox command={defaultGrantCommand} message={defaultError} />
              ) : (
                defaultError && (
                  <div
                    role="alert"
                    class="p-3 rounded-xl border border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-200 break-words"
                  >
                    {defaultError}
                  </div>
                )
              )}
              <div class="p-3 rounded-xl bg-slate-50 dark:bg-white/[0.03] border border-slate-200 dark:border-slate-800 space-y-1">
                <div class="font-semibold text-sm text-slate-900 dark:text-white">{defaultConfirmVol.name}</div>
                <div class="font-mono text-[11px] text-slate-500 dark:text-slate-400 break-all">
                  {defaultConfirmVol.mount_path}
                </div>
              </div>
              <label
                htmlFor="default-apply-cameras"
                class="flex items-start gap-2.5 font-medium text-slate-700 dark:text-slate-200 cursor-pointer"
              >
                <input
                  id="default-apply-cameras"
                  type="checkbox"
                  checked={defaultApplyCameras}
                  onChange={(e) => setDefaultApplyCameras(e.target.checked)}
                  class="mt-0.5"
                />
                <span>{t.value('applyToExistingCamerasLabel')}</span>
              </label>
              <div class="flex justify-end gap-2 pt-2 border-t border-slate-200 dark:border-slate-800">
                <button
                  type="button"
                  onClick={() => setDefaultConfirmVol(null)}
                  class="px-4 py-2 rounded-xl text-xs font-medium border border-slate-300 dark:border-slate-700 cursor-pointer"
                >
                  {t.value('cancel')}
                </button>
                <button
                  type="button"
                  disabled={settingDefault}
                  onClick={handleConfirmSetDefault}
                  class="px-4 py-2 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-700 disabled:opacity-60 cursor-pointer"
                >
                  {t.value('setDefaultVolume')}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      {modalVol && (
        <div
          class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
          onClick={() => {
            if (!saving) setModalVol(null);
          }}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="storage-volume-modal-title"
            onClick={(e) => e.stopPropagation()}
            class="w-full max-w-xl max-h-[90dvh] flex flex-col rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden"
          >
            <div class="flex items-center justify-between px-5 py-4 border-b border-slate-200 dark:border-slate-800 shrink-0">
              <h3 id="storage-volume-modal-title" class="font-bold text-sm text-slate-900 dark:text-white truncate">
                {modalVol === 'new' ? t.value('addVolume') : `${t.value('editVolumeBtn')}: ${modalVol.name}`}
              </h3>
              <button
                type="button"
                disabled={saving}
                aria-label={t.value('close')}
                onClick={() => setModalVol(null)}
                class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 disabled:opacity-50 cursor-pointer"
              >
                <X class="w-4 h-4" />
              </button>
            </div>
            <form onSubmit={handleSave} class="p-5 overflow-y-auto space-y-3.5 text-xs">
              {formGrantCommand ? (
                <StorageGrantBox command={formGrantCommand} message={formError} />
              ) : (
                formError && (
                  <div
                    role="alert"
                    class="p-3 rounded-xl border border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-200 flex items-start gap-2.5"
                  >
                    <AlertTriangle class="w-4 h-4 shrink-0 mt-0.5 text-rose-500" />
                    <div class="whitespace-pre-wrap break-words font-medium leading-relaxed select-text">
                      {formError}
                    </div>
                  </div>
                )
              )}

              <div>
                <label htmlFor="vol-name" class="block font-medium mb-1 text-slate-500">
                  {t.value('volumeNameLabel')}
                </label>
                <input
                  id="vol-name"
                  name="name"
                  type="text"
                  required
                  value={form.name}
                  onInput={(e) => setForm({ ...form, name: e.target.value })}
                  class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                />
              </div>

              {modalVol === 'new' && (
                <div class="space-y-2">
                  <div class="flex items-center justify-between gap-2">
                    <label htmlFor="vol-mount-path" class="block font-medium text-slate-500">
                      {t.value('volumeMountPathLabel')}
                    </label>
                    <button
                      type="button"
                      onClick={handleToggleBrowser}
                      class="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg text-[11px] font-semibold bg-brand-500/15 text-brand-600 dark:text-brand-300 hover:bg-brand-500/25 cursor-pointer"
                    >
                      <FolderOpen class="w-3.5 h-3.5" />
                      <span>{t.value('browseFoldersBtn')}</span>
                    </button>
                  </div>
                  <input
                    id="vol-mount-path"
                    name="mount_path"
                    type="text"
                    required
                    value={form.mount_path}
                    onInput={(e) => {
                      const val = e.target.value;
                      setForm({ ...form, mount_path: val });
                      if (selectedEntry && selectedEntry.path !== val.trim()) {
                        setSelectedEntry(null);
                      }
                      setFormError('');
                      setFormGrantCommand('');
                    }}
                    class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm font-mono"
                  />

                  {activeEntry && (activeOnOsDisk || activeNearFull || activeReadOnly) && (
                    <div class="space-y-2">
                      {activeOnOsDisk && (
                        <div
                          role="status"
                          class="p-2.5 rounded-xl border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-200 flex items-start gap-2"
                        >
                          <AlertTriangle class="w-4 h-4 shrink-0 mt-0.5 text-amber-500" />
                          <div class="space-y-0.5 min-w-0">
                            <div class="font-semibold">{t.value('storageWarnOsDiskTitle')}</div>
                            <div class="text-[11px] opacity-90">{t.value('storageWarnOsDiskDesc')}</div>
                          </div>
                        </div>
                      )}
                      {activeNearFull && (
                        <div
                          role="status"
                          class="p-2.5 rounded-xl border border-rose-500/40 bg-rose-500/10 text-rose-800 dark:text-rose-200 flex items-start gap-2"
                        >
                          <AlertTriangle class="w-4 h-4 shrink-0 mt-0.5 text-rose-500" />
                          <div class="space-y-0.5 min-w-0">
                            <div class="font-semibold">
                              {t.value('storageWarnNearFullTitle', { pct: activeFreePct.toFixed(1) })}
                            </div>
                            <div class="text-[11px] opacity-90">{t.value('storageWarnNearFullDesc')}</div>
                          </div>
                        </div>
                      )}
                      {activeReadOnly && activeEntry.grant_command && !formGrantCommand && (
                        <StorageGrantBox
                          command={activeEntry.grant_command}
                          message={t.value('storageBadgeReadOnly')}
                        />
                      )}
                    </div>
                  )}

                  {browserOpen && (
                    <StoragePickerPanel
                      initialPath={form.mount_path.trim()}
                      onSelectEntry={(entry) => {
                        selectMountEntry(entry);
                        setBrowserOpen(false);
                      }}
                      onClose={() => setBrowserOpen(false)}
                    />
                  )}
                </div>
              )}

              <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
                <div>
                  <label htmlFor="vol-max-quota" class="block font-medium mb-1 text-slate-500">
                    {t.value('storageQuotaLabel')}
                  </label>
                  <input
                    id="vol-max-quota"
                    name="max_quota_gb"
                    type="number"
                    min="0"
                    value={form.max_quota_gb}
                    onInput={(e) => setForm({ ...form, max_quota_gb: e.target.value })}
                    class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                  />
                </div>
                <div>
                  <label htmlFor="vol-reserved-gb" class="block font-medium mb-1 text-slate-500">
                    {t.value('storageReservedGbLabel')}
                  </label>
                  <input
                    id="vol-reserved-gb"
                    name="reserved_free_gb"
                    type="number"
                    min="0"
                    value={form.reserved_free_gb}
                    onInput={(e) => setForm({ ...form, reserved_free_gb: e.target.value })}
                    class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                  />
                </div>
                <div>
                  <label htmlFor="vol-min-free-pct" class="block font-medium mb-1 text-slate-500">
                    {t.value('storageMinFreePctLabel')}
                  </label>
                  <input
                    id="vol-min-free-pct"
                    name="min_free_percent"
                    type="number"
                    min="5"
                    max="50"
                    step="0.5"
                    value={form.min_free_percent}
                    onInput={(e) => setForm({ ...form, min_free_percent: e.target.value })}
                    class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                  />
                </div>
                <div>
                  <label htmlFor="vol-ret-cont" class="block font-medium mb-1 text-slate-500">
                    {t.value('retentionContinuousLabel')}
                  </label>
                  <input
                    id="vol-ret-cont"
                    name="retention_continuous_days"
                    type="number"
                    min="1"
                    max="3650"
                    value={form.retention_continuous_days}
                    onInput={(e) => setForm({ ...form, retention_continuous_days: e.target.value })}
                    class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                  />
                </div>
                <div>
                  <label htmlFor="vol-ret-event" class="block font-medium mb-1 text-slate-500">
                    {t.value('retentionEventLabel')}
                  </label>
                  <input
                    id="vol-ret-event"
                    name="retention_event_days"
                    type="number"
                    min="1"
                    max="3650"
                    value={form.retention_event_days}
                    onInput={(e) => setForm({ ...form, retention_event_days: e.target.value })}
                    class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
                  />
                </div>
              </div>

              <div class="space-y-2 pt-1">
                <label
                  htmlFor="vol-is-default"
                  class="flex items-center gap-2 font-medium text-slate-700 dark:text-slate-300 cursor-pointer"
                >
                  <input
                    id="vol-is-default"
                    name="is_default"
                    type="checkbox"
                    checked={form.is_default}
                    onChange={(e) => setForm({ ...form, is_default: e.target.checked })}
                  />
                  <span>{t.value('setDefaultVolume')}</span>
                </label>

                {modalVol === 'new' && form.is_default && (
                  <label
                    htmlFor="vol-apply-cameras"
                    class="flex items-center gap-2 pl-5 font-medium text-slate-600 dark:text-slate-300 cursor-pointer"
                  >
                    <input
                      id="vol-apply-cameras"
                      name="apply_to_existing_cameras"
                      type="checkbox"
                      checked={form.apply_to_existing_cameras}
                      onChange={(e) =>
                        setForm({ ...form, apply_to_existing_cameras: e.target.checked })
                      }
                    />
                    <span>{t.value('applyToExistingCamerasLabel')}</span>
                  </label>
                )}
              </div>

              <div class="flex justify-end gap-2 pt-3 border-t border-slate-200 dark:border-slate-800">
                <button
                  type="button"
                  onClick={() => setModalVol(null)}
                  class="px-4 py-2 rounded-xl text-xs font-medium border border-slate-300 dark:border-slate-700 cursor-pointer"
                >
                  {t.value('cancel')}
                </button>
                <button
                  type="submit"
                  disabled={saving}
                  class="px-4 py-2 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 disabled:opacity-60 cursor-pointer"
                >
                  {t.value('save')}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      <ConfirmActionModal
        open={Boolean(confirmDeleteVol)}
        title={t.value('confirmDeleteVolumeTitle')}
        message={t.value('confirmDeleteVolumeMsg')}
        itemLabel={
          confirmDeleteVol ? `${confirmDeleteVol.name} (${confirmDeleteVol.mount_path})` : ''
        }
        confirmLabel={t.value('deleteVolumeBtn')}
        cancelLabel={t.value('cancel')}
        tone="danger"
        busy={deletingVol}
        onCancel={() => setConfirmDeleteVol(null)}
        onConfirm={() => confirmDeleteVol && handleDelete(confirmDeleteVol)}
      />
    </div>
  );
}
