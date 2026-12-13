import { useEffect, useState } from 'preact/hooks';
import { X, KeyRound, UserPlus, Trash2 } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import { locale, pushToast, t } from '../state/appStore.js';
import { localizeRole } from '../utils/statusLocalizer.js';

export function UserRbacModal({ onClose }) {
  const [cameras, setCameras] = useState([]);
  const [users, setUsers] = useState([]);
  const [apiKeys, setApiKeys] = useState([]);
  const [newUser, setNewUser] = useState({ username: '', password: '', role: 'viewer' });
  const [newKeyName, setNewKeyName] = useState('');
  const [createdKeyToken, setCreatedKeyToken] = useState('');

  const [selectedSubject, setSelectedSubject] = useState(null);
  const [perms, setPerms] = useState([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === 'Escape') onClose?.();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [onClose]);

  const loadAll = async () => {
    setLoading(true);
    setLoadError('');
    try {
      const [u, k, cams] = await Promise.all([
        apiRequest('/api/v1/users'),
        apiRequest('/api/v1/api-keys'),
        apiRequest('/api/v1/cameras'),
      ]);
      setUsers(u || []);
      setApiKeys(k || []);
      setCameras(cams?.items || cams || []);
    } catch (err) {
      setLoadError(err.message);
      pushToast(err.message, 'error');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadAll();
  }, []);

  const loadPerms = async (subjectType, subjectId, label) => {
    setSelectedSubject({ subjectType, subjectId, label });
    try {
      const existing = await apiRequest(
        `/api/v1/camera-permissions?subject_type=${subjectType}&subject_id=${subjectId}`
      );
      const map = new Map((existing || []).map((p) => [p.camera_id, p]));
      const merged = (cameras || []).map((cam) => {
        const cur = map.get(cam.id);
        return (
          cur || {
            camera_id: cam.id,
            can_view_live: false,
            can_view_playback: false,
            can_export: false,
            can_ptz: false,
            can_configure: false,
          }
        );
      });
      setPerms(merged);
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleCreateUser = async (e) => {
    e.preventDefault();
    try {
      await apiRequest('/api/v1/users', { method: 'POST', body: newUser });
      setNewUser({ username: '', password: '', role: 'viewer' });
      await loadAll();
      pushToast(t.value('userCreatedToast'), 'info');
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const handleCreateKey = async (e) => {
    e.preventDefault();
    try {
      const res = await apiRequest('/api/v1/api-keys', {
        method: 'POST',
        body: { name: newKeyName, role: 'api_client' },
      });
      setCreatedKeyToken(res.raw_token);
      setNewKeyName('');
      await loadAll();
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  const togglePerm = (camId, field) => {
    setPerms((prev) =>
      prev.map((p) => (p.camera_id === camId ? { ...p, [field]: !p[field] } : p))
    );
  };

  const savePerms = async () => {
    if (!selectedSubject) return;
    try {
      await apiRequest('/api/v1/camera-permissions', {
        method: 'PUT',
        body: {
          subject_type: selectedSubject.subjectType,
          subject_id: selectedSubject.subjectId,
          permissions: perms,
        },
      });
      pushToast(t.value('permsSavedToast'), 'info');
    } catch (err) {
      pushToast(err.message, 'error');
    }
  };

  return (
    <div
      class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
      onClick={() => onClose?.()}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="users-rbac-modal-title"
        onClick={(e) => e.stopPropagation()}
        class="w-full max-w-4xl max-h-[90dvh] flex flex-col rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-2xl overflow-hidden"
      >
        <div class="flex items-center justify-between px-5 py-4 border-b border-slate-200 dark:border-slate-800 shrink-0">
          <h3 id="users-rbac-modal-title" class="font-bold text-base text-slate-900 dark:text-white truncate">
            {t.value('usersRbacTitle')}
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

        <div class="p-5 overflow-y-auto space-y-5">
          {loadError && (
            <div
              role="alert"
              class="p-3 rounded-xl border border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-200 flex items-center justify-between gap-2 text-xs"
            >
              <span>{loadError}</span>
              <button
                type="button"
                onClick={loadAll}
                class="px-2.5 py-1 rounded-lg bg-rose-600 text-white font-semibold hover:bg-rose-700 shrink-0 cursor-pointer"
              >
                {t.value('retryBtn')}
              </button>
            </div>
          )}
          {loading && users.length === 0 && (
            <div class="text-xs text-slate-500">{t.value('loadingLabel')}</div>
          )}
          {/* Users & Create User */}
          <div class="grid grid-cols-1 lg:grid-cols-2 gap-4">
            <div class="p-4 rounded-xl border border-slate-200 dark:border-slate-800 space-y-3">
              <form onSubmit={handleCreateUser} class="space-y-2">
                <div class="text-xs font-semibold uppercase tracking-wide text-slate-500">
                  {t.value('createUserBtn')}
                </div>
                <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
                  <input
                    id="rbac-new-username"
                    name="new_username"
                    aria-label={t.value('username')}
                    autoComplete="off"
                    type="text"
                    required
                    placeholder={t.value('username')}
                    value={newUser.username}
                    onInput={(e) => setNewUser({ ...newUser, username: e.target.value })}
                    class="px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-xs"
                  />
                  <input
                    id="rbac-new-password"
                    name="new_password"
                    aria-label={t.value('password')}
                    autoComplete="new-password"
                    type="password"
                    required
                    placeholder={t.value('password')}
                    value={newUser.password}
                    onInput={(e) => setNewUser({ ...newUser, password: e.target.value })}
                    class="px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-xs"
                  />
                  <select
                    id="rbac-new-role"
                    name="new_role"
                    aria-label={t.value('roleLabel')}
                    value={newUser.role}
                    onChange={(e) => setNewUser({ ...newUser, role: e.target.value })}
                    class="px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-xs"
                  >
                    <option value="viewer">{localizeRole('viewer', locale.value)}</option>
                    <option value="operator">{localizeRole('operator', locale.value)}</option>
                    <option value="admin">{localizeRole('admin', locale.value)}</option>
                  </select>
                </div>
                <button
                  type="submit"
                  class="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-semibold bg-brand-500 text-white"
                >
                  <UserPlus class="w-3.5 h-3.5" />
                  <span>{t.value('createUserBtn')}</span>
                </button>
              </form>

              <div class="space-y-1.5 pt-2">
                {users.map((u) => (
                  <div
                    key={u.id}
                    class="flex items-center justify-between gap-2 px-3 py-2 rounded-lg bg-slate-50 dark:bg-white/[0.03] text-xs"
                  >
                    <div class="min-w-0 truncate">
                      <span class="font-semibold">{u.username}</span>{' '}
                      <span class="text-slate-500">({localizeRole(u.role, locale.value)})</span>
                    </div>
                    <div class="flex items-center gap-1.5">
                      {u.role !== 'admin' && (
                        <button
                          type="button"
                          onClick={() =>
                            loadPerms('user', u.id, `${t.value('rbacSubjectUser')}: ${u.username}`)
                          }
                          class="px-2 py-1 rounded bg-brand-500/15 text-brand-700 dark:text-brand-300 font-medium"
                        >
                          RBAC
                        </button>
                      )}
                      {u.username !== 'admin' && (
                        <button
                          type="button"
                          aria-label={`${t.value('deleteBtn')} ${u.username}`}
                          onClick={async () => {
                            try {
                              await apiRequest(`/api/v1/users/${u.id}`, { method: 'DELETE' });
                              pushToast(t.value('deletedSuccessToast'), 'info');
                              await loadAll();
                            } catch (err) {
                              pushToast(err.message, 'error');
                            }
                          }}
                          class="p-1 text-rose-500 hover:bg-rose-500/10 rounded cursor-pointer"
                        >
                          <Trash2 class="w-3.5 h-3.5" />
                        </button>
                      )}
                    </div>
                  </div>
                ))}
              </div>
            </div>

            {/* API Keys */}
            <div class="p-4 rounded-xl border border-slate-200 dark:border-slate-800 space-y-3">
              <form onSubmit={handleCreateKey} class="space-y-2">
                <div class="text-xs font-semibold uppercase tracking-wide text-slate-500">
                  {t.value('createApiKeyBtn')}
                </div>
                <div class="flex flex-wrap sm:flex-nowrap gap-2 min-w-0">
                  <input
                    id="rbac-new-api-key-name"
                    name="api_key_name"
                    aria-label={t.value('createApiKeyBtn')}
                    type="text"
                    required
                    placeholder={t.value('apiKeyNamePlaceholder')}
                    value={newKeyName}
                    onInput={(e) => setNewKeyName(e.target.value)}
                    class="flex-1 min-w-0 px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-xs"
                  />
                  <button
                    type="submit"
                    class="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-semibold bg-brand-500 text-white shrink-0 cursor-pointer"
                  >
                    <KeyRound class="w-3.5 h-3.5" />
                    <span>{t.value('createApiKeyBtn')}</span>
                  </button>
                </div>
              </form>

              {createdKeyToken && (
                <div class="p-2.5 rounded-lg bg-amber-500/10 border border-amber-500/30 text-xs break-all">
                  <strong>{t.value('apiKeyTokenLabel')}:</strong> {createdKeyToken}
                </div>
              )}

              <div class="space-y-1.5 pt-2">
                {apiKeys.map((k) => (
                  <div
                    key={k.id}
                    class="flex items-center justify-between gap-2 px-3 py-2 rounded-lg bg-slate-50 dark:bg-white/[0.03] text-xs"
                  >
                    <div class="truncate">
                      <span class="font-semibold">{k.name}</span>{' '}
                      <span class="text-slate-500">({k.key_prefix}...)</span>
                    </div>
                    <div class="flex items-center gap-1.5 shrink-0">
                      <button
                        type="button"
                        onClick={() =>
                          loadPerms('api_key', k.id, `${t.value('rbacSubjectApiKey')}: ${k.name}`)
                        }
                        class="px-2 py-1 rounded bg-brand-500/15 text-brand-700 dark:text-brand-300 font-medium"
                      >
                        RBAC
                      </button>
                      <button
                        type="button"
                        aria-label={`${t.value('deleteBtn')} ${k.name}`}
                        onClick={async () => {
                          try {
                            await apiRequest(`/api/v1/api-keys/${k.id}`, { method: 'DELETE' });
                            pushToast(t.value('deletedSuccessToast'), 'info');
                            await loadAll();
                          } catch (err) {
                            pushToast(err.message, 'error');
                          }
                        }}
                        class="p-1 text-rose-500 hover:bg-rose-500/10 rounded cursor-pointer"
                      >
                        <Trash2 class="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            </div>
          </div>

          {/* Per-Camera RBAC Matrix */}
          {selectedSubject && (
            <div class="p-4 rounded-xl border border-brand-500/30 bg-brand-500/5 space-y-3">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="font-semibold text-sm min-w-0 truncate">
                  {t.value('permsTitle')} — {selectedSubject.label}
                </div>
                <button
                  type="button"
                  onClick={savePerms}
                  class="px-3 py-1.5 rounded-lg text-xs font-semibold bg-brand-500 text-white"
                >
                  {t.value('savePerms')}
                </button>
              </div>
              <div class="overflow-x-auto">
                <table class="w-full text-xs text-left">
                  <thead>
                    <tr class="border-b border-slate-200 dark:border-slate-700">
                      <th class="py-2 pr-3">{t.value('rbacColCamera')}</th>
                      <th class="py-2 px-2">{t.value('rbacColLive')}</th>
                      <th class="py-2 px-2">{t.value('rbacColPlayback')}</th>
                      <th class="py-2 px-2">{t.value('rbacColExport')}</th>
                      <th class="py-2 px-2">PTZ</th>
                      <th class="py-2 px-2">{t.value('rbacColConfigure')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {perms.map((p) => {
                      const camName = cameras.find((c) => c.id === p.camera_id)?.name || `#${p.camera_id}`;
                      return (
                        <tr key={p.camera_id} class="border-b border-slate-200/50 dark:border-slate-800">
                          <td class="py-2 pr-3 font-medium">{camName}</td>
                          {['can_view_live', 'can_view_playback', 'can_export', 'can_ptz', 'can_configure'].map((f) => (
                            <td key={f} class="py-2 px-2">
                              <input
                                id={`rbac-perm-${p.camera_id}-${f}`}
                                name={`perm_${p.camera_id}_${f}`}
                                aria-label={`${camName} ${f}`}
                                type="checkbox"
                                checked={p[f]}
                                onChange={() => togglePerm(p.camera_id, f)}
                              />
                            </td>
                          ))}
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </div>
          )}
        </div>

        <div class="flex justify-end px-5 py-3.5 border-t border-slate-200 dark:border-slate-800 shrink-0">
          <button
            type="button"
            onClick={onClose}
            class="h-9 px-4 rounded-xl text-sm font-medium border border-slate-300 dark:border-slate-700 cursor-pointer"
          >
            {t.value('close')}
          </button>
        </div>
      </div>
    </div>
  );
}
