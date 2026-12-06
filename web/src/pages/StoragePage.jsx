import { useEffect, useState } from 'preact/hooks';
import {
  AlertTriangle,
  ArrowUp,
  Check,
  Edit3,
  Folder,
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

function joinChildPath(basePath, childName) {
  const cleanChild = (childName || '').trim().replace(/^[\\/]+|[\\/]+$/g, '');
  if (!cleanChild || cleanChild.includes('..') || cleanChild.includes('/') || cleanChild.includes('\\')) {
    return null;
  }
  const sep = basePath.includes('\\') && !basePath.includes('/') ? '\\' : '/';
  const cleanBase = basePath.replace(/[\\/]+$/, '');
  return `${cleanBase}${sep}${cleanChild}`;
}

export function StoragePage() {
  const isAdmin = authUser.value?.user?.role === 'admin';
  const [loading, setLoading] = useState(true);
  const [modalVol, setModalVol] = useState(null);
  const [form, setForm] = useState(EMPTY_FORM);
  const [formError, setFormError] = useState('');
  const [formGrantCommand, setFormGrantCommand] = useState('');
  const [saving, setSaving] = useState(false);

  const [browserOpen, setBrowserOpen] = useState(false);
  const [browseLoading, setBrowseLoading] = useState(false);
  const [browseError, setBrowseError] = useState('');
  const [browseData, setBrowseData] = useState(null);
  const [newSubfolder, setNewSubfolder] = useState('');

  const [defaultConfirmVol, setDefaultConfirmVol] = useState(null);
  const [defaultApplyCameras, setDefaultApplyCameras] = useState(true);
  const [defaultError, setDefaultError] = useState('');
  const [defaultGrantCommand, setDefaultGrantCommand] = useState('');
  const [settingDefault, setSettingDefault] = useState(false);
  const [confirmDeleteVol, setConfirmDeleteVol] = useState(null);
  const [deletingVol, setDeletingVol] = useState(false);

  const loadVolumes = async () => {
    setLoading(true);
    await refreshStorageVolumes();
    setLoading(false);
  };

  useEffect(() => {
    loadVolumes();
  }, []);

  const loadBrowse = async (targetPath = '') => {
    setBrowseLoading(true);
    setBrowseError('');
    try {
      const qs = targetPath ? `?path=${encodeURIComponent(targetPath)}` : '';
      const data = await apiRequest(`/api/v1/storage/browse${qs}`);
      setBrowseData(data);
    } catch (err) {
      setBrowseError(err.message);
    } finally {
      setBrowseLoading(false);
    }
  };

  const openCreate = () => {
    setForm(EMPTY_FORM);
    setFormError('');
    setFormGrantCommand('');
    setBrowserOpen(false);
    setBrowseError('');
    setNewSubfolder('');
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
    setBrowserOpen(false);
    setModalVol(vol);
  };

  const selectMountPath = (pickedPath) => {
    setForm((prev) => ({
      ...prev,
      mount_path: pickedPath,
      name: prev.name.trim() ? prev.name : inferVolumeName(pickedPath),
    }));
    setFormError('');
    setFormGrantCommand('');
  };

  const handleToggleBrowser = () => {
    const next = !browserOpen;
    setBrowserOpen(next);
    if (next) {
      loadBrowse(form.mount_path.trim());
    }
  };

  const handleAppendSubfolder = () => {
    const base = browseData?.current_path || form.mount_path.trim();
    if (!base) return;
    const joined = joinChildPath(base, newSubfolder);
    if (!joined) return;
    selectMountPath(joined);
    setNewSubfolder('');
    setBrowserOpen(false);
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
        await apiRequest('/api/v1/storage/volumes', {
          method: 'POST',
          body: {
            ...payload,
            mount_path: form.mount_path.trim(),
            apply_to_existing_cameras: Boolean(form.is_default && form.apply_to_existing_cameras),
          },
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

  return (
    <div class="space-y-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-xl font-bold text-slate-900 dark:text-white flex items-center gap-2">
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

      {loading && volumes.length === 0 ? (
        <div class="p-8 text-center text-sm text-slate-500">{t.value('loadingLabel')}</div>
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
        <div class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm">
          <div class="w-full max-w-md rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden">
            <div class="flex items-center justify-between px-5 py-4 border-b border-slate-200 dark:border-slate-800">
              <h3 class="font-bold text-sm text-slate-900 dark:text-white flex items-center gap-2">
                <Star class="w-4 h-4 text-emerald-500" />
                <span>{t.value('setDefaultConfirmTitle')}</span>
              </h3>
              <button
                type="button"
                onClick={() => setDefaultConfirmVol(null)}
                class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
              >
                <X class="w-4 h-4" />
              </button>
            </div>
            <div class="p-5 space-y-4 text-xs">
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
        <div class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm">
          <div class="w-full max-w-xl max-h-[90dvh] flex flex-col rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden">
            <div class="flex items-center justify-between px-5 py-4 border-b border-slate-200 dark:border-slate-800 shrink-0">
              <h3 class="font-bold text-sm text-slate-900 dark:text-white truncate">
                {modalVol === 'new' ? t.value('addVolume') : `${t.value('editVolumeBtn')}: ${modalVol.name}`}
              </h3>
              <button
                type="button"
                onClick={() => setModalVol(null)}
                class="p-1.5 rounded-lg hover:bg-slate-100 dark:hover:bg-white/10 cursor-pointer"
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
                      setForm({ ...form, mount_path: e.target.value });
                      setFormError('');
                      setFormGrantCommand('');
                    }}
                    class="w-full px-3 py-2 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm font-mono"
                  />

                  {browserOpen && (
                    <div class="p-3 rounded-xl border border-slate-200 dark:border-slate-800 bg-slate-50 dark:bg-[#0b110e] space-y-2.5">
                      {browseLoading && <div class="text-slate-500">{t.value('loadingLabel')}</div>}
                      {browseError && (
                        <div class="text-rose-600 dark:text-rose-400 break-words">{browseError}</div>
                      )}
                      {browseData && (
                        <>
                          {browseData.suggested_roots?.length > 0 && (
                            <div class="space-y-1.5">
                              <div class="text-[11px] font-semibold text-slate-500 uppercase tracking-wide">
                                {t.value('browseSuggestedTitle')}
                              </div>
                              <div class="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
                                {browseData.suggested_roots.map((item) => (
                                  <div
                                    key={item.path}
                                    class="flex items-center justify-between gap-1.5 p-2 rounded-lg border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111a15]"
                                  >
                                    <button
                                      type="button"
                                      onClick={() => loadBrowse(item.path)}
                                      class="min-w-0 text-left flex-1 hover:text-brand-500 cursor-pointer"
                                    >
                                      <div class="font-semibold text-slate-800 dark:text-slate-100 truncate">
                                        {item.name}
                                      </div>
                                      <div class="text-[10px] font-mono text-slate-500 truncate">
                                        {item.path}
                                      </div>
                                      {item.total_bytes > 0 && (
                                        <div class="text-[10px] text-emerald-600 dark:text-emerald-400 tabular-nums">
                                          {formatBytes(item.free_bytes)} free
                                        </div>
                                      )}
                                    </button>
                                    {item.selectable && (
                                      <button
                                        type="button"
                                        onClick={() => {
                                          selectMountPath(item.path);
                                          setBrowserOpen(false);
                                        }}
                                        class="shrink-0 p-1.5 rounded-lg bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/25 cursor-pointer"
                                        title={t.value('browseUseThisFolder')}
                                      >
                                        <Check class="w-3.5 h-3.5" />
                                      </button>
                                    )}
                                  </div>
                                ))}
                              </div>
                            </div>
                          )}

                          {browseData.current_path && (
                            <div class="pt-2 border-t border-slate-200 dark:border-slate-800 space-y-2">
                              <div class="flex flex-wrap items-center justify-between gap-2">
                                <div class="font-mono text-[11px] text-slate-700 dark:text-slate-300 break-all">
                                  {browseData.current_path}
                                </div>
                                <div class="flex items-center gap-1.5 shrink-0">
                                  {browseData.parent_path && (
                                    <button
                                      type="button"
                                      onClick={() => loadBrowse(browseData.parent_path)}
                                      class="inline-flex items-center gap-1 px-2 py-1 rounded-lg border border-slate-300 dark:border-slate-700 hover:bg-slate-200/60 dark:hover:bg-white/10 cursor-pointer"
                                    >
                                      <ArrowUp class="w-3 h-3" />
                                      <span>{t.value('browseUpBtn')}</span>
                                    </button>
                                  )}
                                  <button
                                    type="button"
                                    onClick={() => {
                                      selectMountPath(browseData.current_path);
                                      setBrowserOpen(false);
                                    }}
                                    class="inline-flex items-center gap-1 px-2 py-1 rounded-lg bg-emerald-600 text-white hover:bg-emerald-700 cursor-pointer"
                                  >
                                    <Check class="w-3 h-3" />
                                    <span>{t.value('browseUseThisFolder')}</span>
                                  </button>
                                </div>
                              </div>

                              <div class="flex items-center gap-1.5">
                                <input
                                  type="text"
                                  value={newSubfolder}
                                  placeholder={t.value('browseNewSubfolderPlaceholder')}
                                  onInput={(e) => setNewSubfolder(e.target.value)}
                                  class="flex-1 min-w-0 px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#111a15] text-xs"
                                />
                                <button
                                  type="button"
                                  onClick={handleAppendSubfolder}
                                  disabled={!newSubfolder.trim()}
                                  class="px-2.5 py-1.5 rounded-lg bg-brand-500 text-white font-semibold hover:bg-brand-600 disabled:opacity-50 cursor-pointer shrink-0"
                                >
                                  {t.value('browseAppendSubfolderBtn')}
                                </button>
                              </div>

                              {browseData.directories?.length > 0 && (
                                <div class="space-y-1 max-h-36 overflow-y-auto pr-1">
                                  <div class="text-[11px] font-semibold text-slate-500 uppercase tracking-wide">
                                    {t.value('browseSubfoldersTitle')}
                                  </div>
                                  {browseData.directories.map((dir) => (
                                    <div
                                      key={dir.path}
                                      class="flex items-center justify-between gap-2 px-2 py-1.5 rounded-lg hover:bg-slate-200/60 dark:hover:bg-white/5"
                                    >
                                      <button
                                        type="button"
                                        onClick={() => loadBrowse(dir.path)}
                                        class="min-w-0 flex-1 flex items-center gap-2 text-left cursor-pointer"
                                      >
                                        <Folder class="w-3.5 h-3.5 text-amber-500 shrink-0" />
                                        <span class="truncate text-slate-800 dark:text-slate-200">
                                          {dir.name}
                                        </span>
                                      </button>
                                      {dir.selectable && (
                                        <button
                                          type="button"
                                          onClick={() => {
                                            selectMountPath(dir.path);
                                            setBrowserOpen(false);
                                          }}
                                          class="shrink-0 px-2 py-0.5 rounded bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/25 cursor-pointer"
                                        >
                                          {t.value('browseUseThisFolder')}
                                        </button>
                                      )}
                                    </div>
                                  ))}
                                </div>
                              )}
                            </div>
                          )}
                        </>
                      )}
                    </div>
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
