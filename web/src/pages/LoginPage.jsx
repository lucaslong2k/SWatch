import { useState } from 'preact/hooks';
import { Shield, Sun, Moon, Languages } from 'lucide-preact';
import { apiRequest } from '../utils/apiClient.js';
import {
  locale,
  markSessionActive,
  mustChangePassword,
  pushToast,
  refreshOverview,
  refreshSession,
  t,
  theme,
  toggleLocale,
  toggleTheme,
} from '../state/appStore.js';

export function LoginPage() {
  const [username, setUsername] = useState('admin');
  const [password, setPassword] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');

  const handleSubmit = async (e) => {
    e.preventDefault();
    setError('');
    setLoading(true);
    try {
      await apiRequest('/api/v1/auth/login', {
        method: 'POST',
        body: { username: username.trim(), password },
      });
      markSessionActive();
      await refreshSession({ force: true });
      if (!mustChangePassword.value) await refreshOverview();
      pushToast(t.value('loginSuccessToast'), 'info');
    } catch (err) {
      setError(err.message);
    } finally {
      setLoading(false);
    }
  };

  return (
    <div class="min-h-screen flex flex-col justify-between p-4 sm:p-6 bg-[#f3f6f4] dark:bg-[#0b110e]">
      <div class="flex justify-end gap-2">
        <button
          type="button"
          onClick={toggleLocale}
          aria-label={t.value('ariaToggleLanguage')}
          class="h-9 inline-flex items-center gap-1.5 px-3 rounded-lg text-xs font-semibold border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111a15] cursor-pointer"
        >
          <Languages class="w-3.5 h-3.5" />
          <span>{locale.value.toUpperCase()}</span>
        </button>
        <button
          type="button"
          onClick={toggleTheme}
          aria-label={t.value('ariaToggleTheme')}
          class="h-9 w-9 inline-flex items-center justify-center rounded-lg border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111a15] cursor-pointer"
        >
          {theme.value === 'dark' ? <Sun class="w-4 h-4" /> : <Moon class="w-4 h-4" />}
        </button>
      </div>

      <div class="w-full max-w-md mx-auto my-auto">
        <div class="p-6 sm:p-8 rounded-2xl border border-slate-200 dark:border-emerald-950/70 bg-white dark:bg-[#111a15] shadow-xl space-y-6">
          <div class="flex items-center gap-3 min-w-0">
            <div class="w-11 h-11 rounded-2xl bg-brand-500 text-white flex items-center justify-center font-bold shadow shrink-0">
              <Shield class="w-5 h-5" />
            </div>
            <div class="min-w-0">
              <h1 class="text-lg font-bold text-slate-900 dark:text-white">{t.value('loginTitle')}</h1>
              <p class="text-xs text-slate-500 dark:text-slate-400">{t.value('loginDesc')}</p>
            </div>
          </div>

          <form onSubmit={handleSubmit} class="space-y-4">
            <div>
              <label
                htmlFor="login-username"
                class="block text-xs font-semibold mb-1.5 text-slate-600 dark:text-slate-300"
              >
                {t.value('username')}
              </label>
              <input
                id="login-username"
                name="username"
                type="text"
                autoComplete="username"
                required
                value={username}
                onInput={(e) => setUsername(e.target.value)}
                class="w-full px-3.5 py-2.5 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>

            <div>
              <label
                htmlFor="login-password"
                class="block text-xs font-semibold mb-1.5 text-slate-600 dark:text-slate-300"
              >
                {t.value('password')}
              </label>
              <input
                id="login-password"
                name="password"
                type="password"
                autoComplete="current-password"
                required
                value={password}
                onInput={(e) => setPassword(e.target.value)}
                class="w-full px-3.5 py-2.5 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm"
              />
            </div>

            {error && (
              <div class="p-3 rounded-xl bg-rose-500/10 border border-rose-500/30 text-xs font-medium text-rose-600 dark:text-rose-400">
                {error}
              </div>
            )}

            <button
              type="submit"
              disabled={loading}
              class="h-10 w-full px-4 rounded-xl text-sm font-semibold bg-brand-500 text-white hover:bg-brand-600 transition-colors disabled:opacity-60 cursor-pointer"
            >
              {loading ? t.value('signingIn') : t.value('signIn')}
            </button>
          </form>
        </div>
      </div>

      <div class="text-center text-xs text-slate-400">{t.value('loginFooterTagline')}</div>
    </div>
  );
}
