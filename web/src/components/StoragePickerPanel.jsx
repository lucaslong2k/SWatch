import { useEffect, useRef, useState } from 'preact/hooks';
import {
  AlertTriangle,
  ArrowUp,
  Check,
  Copy,
  Folder,
  FolderPlus,
  HardDrive,
  RefreshCw,
} from 'lucide-preact';
import { STORAGE_PERMISSION_REQUIRED_CODE, apiRequest } from '../utils/apiClient.js';
import { copyTextToClipboard } from '../utils/clipboard.js';
import { formatBytes } from '../utils/formatters.js';
import { pushToast, t } from '../state/appStore.js';
import { StorageGrantBox } from './StorageGrantBox.jsx';

function EntryBadges({ entry }) {
  return (
    <div class="flex flex-wrap items-center gap-1 mt-1">
      {entry.is_external && (
        <span class="px-1.5 py-0.5 rounded text-[10px] font-semibold bg-sky-500/15 text-sky-700 dark:text-sky-300">
          {t.value('storageBadgeExternal')}
        </span>
      )}
      {entry.on_os_disk && (
        <span class="px-1.5 py-0.5 rounded text-[10px] font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300">
          {t.value('storageBadgeOsDisk')}
        </span>
      )}
      {entry.near_full && (
        <span class="px-1.5 py-0.5 rounded text-[10px] font-semibold bg-rose-500/15 text-rose-700 dark:text-rose-300">
          {t.value('storageBadgeNearFull')}
        </span>
      )}
      {!entry.writable && (
        <span class="px-1.5 py-0.5 rounded text-[10px] font-semibold bg-slate-500/15 text-slate-700 dark:text-slate-300">
          {t.value('storageBadgeReadOnly')}
        </span>
      )}
      {entry.filesystem_type && (
        <span class="px-1.5 py-0.5 rounded text-[10px] font-mono bg-slate-200/80 dark:bg-white/10 text-slate-700 dark:text-slate-300">
          {entry.filesystem_type}
        </span>
      )}
      {entry.device_label && (
        <span class="px-1.5 py-0.5 rounded text-[10px] bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 truncate max-w-[140px]">
          {t.value('storageLabelPrefix', { label: entry.device_label })}
        </span>
      )}
    </div>
  );
}

export function StoragePickerPanel({ initialPath = '', onSelectEntry, onClose }) {
  const [browseLoading, setBrowseLoading] = useState(false);
  const [browseError, setBrowseError] = useState('');
  const [browseGrantCmd, setBrowseGrantCmd] = useState('');
  const [browseDisconnected, setBrowseDisconnected] = useState(false);
  const [browseData, setBrowseData] = useState(null);
  const [newFolderName, setNewFolderName] = useState('');
  const [creatingFolder, setCreatingFolder] = useState(false);
  const [copiedDevice, setCopiedDevice] = useState('');
  const copiedTimerRef = useRef(null);

  useEffect(() => () => {
    if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
  }, []);

  const loadBrowse = async (targetPath = '') => {
    setBrowseLoading(true);
    setBrowseError('');
    setBrowseGrantCmd('');
    setBrowseDisconnected(false);
    try {
      const qs = targetPath ? `?path=${encodeURIComponent(targetPath)}` : '';
      const data = await apiRequest(`/api/v1/storage/browse${qs}`);
      setBrowseData(data);
    } catch (err) {
      setBrowseError(err.message);
      if (err.code === STORAGE_PERMISSION_REQUIRED_CODE && err.grantCommand) {
        setBrowseGrantCmd(err.grantCommand);
      }
      if (err.code === 'ERR_STORAGE_DEVICE_DISCONNECTED') {
        setBrowseDisconnected(true);
      }
    } finally {
      setBrowseLoading(false);
    }
  };

  useEffect(() => {
    loadBrowse(initialPath);
  }, []);

  const handleSelect = (entry) => {
    onSelectEntry(entry);
    if (onClose) onClose();
  };

  const handleCreateFolder = async () => {
    const parent = browseData?.current_path;
    const trimmed = newFolderName.trim();
    if (!parent || !trimmed || creatingFolder) return;
    setCreatingFolder(true);
    setBrowseError('');
    setBrowseGrantCmd('');
    setBrowseDisconnected(false);
    try {
      const res = await apiRequest('/api/v1/storage/mkdir', {
        method: 'POST',
        body: {
          parent_path: parent,
          folder_name: trimmed,
          expected_dev_id: browseData?.current_entry?.dev_id ?? null,
        },
      });
      setNewFolderName('');
      pushToast(
        res?.created
          ? t.value('storageFolderCreatedToast', { name: res.entry?.name || trimmed })
          : t.value('storageFolderSelectedExistingToast', { name: res.entry?.name || trimmed }),
        'info',
      );
      if (res?.entry) {
        onSelectEntry(res.entry);
        await loadBrowse(res.entry.path);
      } else {
        await loadBrowse(parent);
      }
    } catch (err) {
      setBrowseError(err.message);
      if (err.code === STORAGE_PERMISSION_REQUIRED_CODE && err.grantCommand) {
        setBrowseGrantCmd(err.grantCommand);
      }
      if (err.code === 'ERR_STORAGE_DEVICE_DISCONNECTED') {
        setBrowseDisconnected(true);
      }
      pushToast(err.message, 'error');
    } finally {
      setCreatingFolder(false);
    }
  };

  const handleCopyMountHint = async (dev) => {
    if (!dev?.mount_hint_command) return;
    try {
      const ok = await copyTextToClipboard(dev.mount_hint_command);
      if (ok) {
        setCopiedDevice(dev.device_path);
        pushToast(t.value('copiedCommandBtn'), 'info');
        if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
        copiedTimerRef.current = setTimeout(() => setCopiedDevice(''), 2000);
      } else {
        pushToast(t.value('copyFailedToast'), 'error');
      }
    } catch {
      pushToast(t.value('copyFailedToast'), 'error');
    }
  };

  return (
    <div class="p-3 rounded-xl border border-slate-200 dark:border-slate-800 bg-slate-50 dark:bg-[#0b110e] space-y-3">
      <div class="flex items-center justify-between gap-2">
        <div class="text-[11px] font-semibold text-slate-500 uppercase tracking-wide">
          {t.value('browseSuggestedTitle')}
        </div>
        <button
          type="button"
          onClick={() => loadBrowse(browseData?.current_path || '')}
          disabled={browseLoading}
          class="inline-flex items-center gap-1 px-2 py-1 rounded-lg text-[11px] font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-200/60 dark:hover:bg-white/10 disabled:opacity-50 cursor-pointer"
        >
          <RefreshCw class={`w-3 h-3 ${browseLoading ? 'animate-spin' : ''}`} />
          <span>{t.value('storageRefreshDevicesBtn')}</span>
        </button>
      </div>

      {browseGrantCmd ? (
        <StorageGrantBox command={browseGrantCmd} message={browseError} />
      ) : (
        browseError && (
          <div
            role="alert"
            class="p-2.5 rounded-xl border border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-200 flex items-start justify-between gap-2 text-xs"
          >
            <div class="flex items-start gap-2 min-w-0">
              <AlertTriangle class="w-4 h-4 shrink-0 mt-0.5 text-rose-500" />
              <span class="break-words">{browseError}</span>
            </div>
            <button
              type="button"
              onClick={() => loadBrowse(browseDisconnected ? '' : browseData?.current_path || '')}
              class="shrink-0 px-2 py-1 rounded-lg bg-rose-600 text-white text-[11px] font-semibold hover:bg-rose-700 cursor-pointer"
            >
              {browseDisconnected ? t.value('storageRefreshDevicesBtn') : t.value('retryBtn')}
            </button>
          </div>
        )
      )}

      {browseLoading && !browseData && (
        <div class="text-slate-500 text-xs">{t.value('loadingLabel')}</div>
      )}

      {browseData && (
        <>
          {browseData.suggested_roots?.length > 0 && (
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
              {browseData.suggested_roots.map((item) => (
                <div
                  key={item.path}
                  class="flex items-start justify-between gap-1.5 p-2.5 rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111a15]"
                >
                  <button
                    type="button"
                    onClick={() => loadBrowse(item.path)}
                    class="min-w-0 text-left flex-1 hover:text-brand-500 cursor-pointer"
                  >
                    <div class="font-semibold text-slate-800 dark:text-slate-100 truncate">
                      {item.label_key ? t.value(item.label_key, item.label_params) : item.name}
                    </div>
                    <div class="text-[10px] font-mono text-slate-500 truncate">{item.path}</div>
                    {item.total_bytes > 0 && (
                      <div class="text-[10px] text-emerald-600 dark:text-emerald-400 tabular-nums mt-0.5">
                        {formatBytes(item.free_bytes)} / {formatBytes(item.total_bytes)} (
                        {item.free_percent.toFixed(0)}% {t.value('storageFreeSuffix')})
                      </div>
                    )}
                    <EntryBadges entry={item} />
                  </button>
                  {item.selectable && (
                    <button
                      type="button"
                      onClick={() => handleSelect(item)}
                      class="shrink-0 p-1.5 rounded-lg bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/25 cursor-pointer"
                      title={t.value('browseUseThisFolder')}
                      aria-label={t.value('browseUseThisFolder')}
                    >
                      <Check class="w-3.5 h-3.5" />
                    </button>
                  )}
                </div>
              ))}
            </div>
          )}

          {browseData.unmounted_devices?.length > 0 && (
            <div class="pt-2 border-t border-slate-200 dark:border-slate-800 space-y-2">
              <div class="space-y-0.5">
                <div class="text-[11px] font-semibold text-amber-700 dark:text-amber-300 uppercase tracking-wide flex items-center gap-1.5">
                  <HardDrive class="w-3.5 h-3.5" />
                  <span>{t.value('storageUnmountedTitle')}</span>
                </div>
                <div class="text-[11px] text-slate-500 dark:text-slate-400">
                  {t.value('storageUnmountedHint')}
                </div>
              </div>
              <div class="space-y-2">
                {browseData.unmounted_devices.map((dev) => (
                  <div
                    key={dev.device_path}
                    class="p-2.5 rounded-xl border border-amber-500/35 bg-amber-500/5 space-y-1.5"
                  >
                    <div class="flex flex-wrap items-center justify-between gap-2">
                      <div class="min-w-0">
                        <div class="flex flex-wrap items-center gap-1.5">
                          <span class="font-mono font-semibold text-xs text-slate-900 dark:text-white">
                            {dev.device_path}
                          </span>
                          <span class="px-1.5 py-0.5 rounded text-[10px] font-semibold bg-sky-500/15 text-sky-700 dark:text-sky-300">
                            {t.value('storageBadgeExternal')}
                          </span>
                          <span class="px-1.5 py-0.5 rounded text-[10px] font-semibold bg-amber-500/20 text-amber-800 dark:text-amber-200">
                            {t.value('storageBadgeUnmounted')}
                          </span>
                          <span class="px-1.5 py-0.5 rounded text-[10px] font-mono bg-slate-200/80 dark:bg-white/10 text-slate-700 dark:text-slate-300">
                            {dev.filesystem_type || t.value('storageUnformattedLabel')}
                          </span>
                          {dev.label && (
                            <span class="px-1.5 py-0.5 rounded text-[10px] bg-emerald-500/10 text-emerald-700 dark:text-emerald-300">
                              {t.value('storageLabelPrefix', { label: dev.label })}
                            </span>
                          )}
                        </div>
                        <div class="text-[11px] text-slate-500 tabular-nums mt-0.5">
                          {formatBytes(dev.size_bytes)}
                        </div>
                      </div>
                      {dev.mount_hint_command && (
                        <button
                          type="button"
                          onClick={() => handleCopyMountHint(dev)}
                          class="shrink-0 inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-slate-900 text-emerald-300 hover:bg-slate-800 text-[11px] font-semibold cursor-pointer"
                        >
                          {copiedDevice === dev.device_path ? (
                            <Check class="w-3 h-3 text-emerald-400" />
                          ) : (
                            <Copy class="w-3 h-3" />
                          )}
                          <span>
                            {copiedDevice === dev.device_path
                              ? t.value('copiedCommandBtn')
                              : t.value('storageCopyMountCmdBtn')}
                          </span>
                        </button>
                      )}
                    </div>
                    {dev.mount_hint_command && (
                      <code class="block rounded-lg bg-slate-900 text-emerald-300 px-2.5 py-1.5 font-mono text-[10px] break-all select-all">
                        {dev.mount_hint_command}
                      </code>
                    )}
                  </div>
                ))}
              </div>
            </div>
          )}

          {browseData.current_path && (
            <div class="pt-2 border-t border-slate-200 dark:border-slate-800 space-y-2.5">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="min-w-0">
                  <div class="font-mono text-[11px] text-slate-800 dark:text-slate-200 break-all font-semibold">
                    {browseData.current_path}
                  </div>
                  {browseData.current_entry && <EntryBadges entry={browseData.current_entry} />}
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
                  {browseData.current_entry?.selectable && (
                    <button
                      type="button"
                      onClick={() => handleSelect(browseData.current_entry)}
                      class="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-emerald-600 text-white hover:bg-emerald-700 font-semibold cursor-pointer"
                    >
                      <Check class="w-3 h-3" />
                      <span>{t.value('browseUseThisFolder')}</span>
                    </button>
                  )}
                </div>
              </div>

              <div class="flex flex-wrap sm:flex-nowrap items-center gap-1.5">
                <input
                  id="storage-picker-new-folder"
                  name="new_folder_name"
                  aria-label={t.value('browseNewSubfolderPlaceholder')}
                  type="text"
                  value={newFolderName}
                  placeholder={t.value('browseNewSubfolderPlaceholder')}
                  onInput={(e) => setNewFolderName(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault();
                      handleCreateFolder();
                    }
                  }}
                  class="flex-1 min-w-0 px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#111a15] text-xs"
                />
                <button
                  type="button"
                  onClick={handleCreateFolder}
                  disabled={!newFolderName.trim() || creatingFolder}
                  class="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg bg-brand-500 text-white font-semibold hover:bg-brand-600 disabled:opacity-50 cursor-pointer shrink-0"
                >
                  <FolderPlus class="w-3.5 h-3.5" />
                  <span>
                    {creatingFolder
                      ? t.value('storageCreatingFolderBtn')
                      : t.value('storageCreateFolderBtn')}
                  </span>
                </button>
              </div>

              {browseData.directories?.length > 0 ? (
                <div class="space-y-1 max-h-40 overflow-y-auto pr-1">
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
                        <span class="truncate text-slate-800 dark:text-slate-200">{dir.name}</span>
                        {!dir.writable && (
                          <span class="shrink-0 px-1.5 py-0.5 rounded text-[10px] bg-slate-500/15 text-slate-600 dark:text-slate-400">
                            {t.value('storageBadgeReadOnly')}
                          </span>
                        )}
                      </button>
                      {dir.selectable && (
                        <button
                          type="button"
                          onClick={() => handleSelect(dir)}
                          class="shrink-0 px-2 py-0.5 rounded bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/25 cursor-pointer"
                        >
                          {t.value('browseUseThisFolder')}
                        </button>
                      )}
                    </div>
                  ))}
                </div>
              ) : (
                <div class="text-[11px] text-slate-500 dark:text-slate-400 italic">
                  {t.value('emptyStorageSubfolders')}
                </div>
              )}
            </div>
          )}
        </>
      )}
    </div>
  );
}
