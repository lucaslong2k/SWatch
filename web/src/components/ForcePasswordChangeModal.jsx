import { useState } from 'preact/hooks';
import { KeyRound, LogOut } from 'lucide-preact';
import { changePassword, logout, pushToast, t } from '../state/appStore.js';
import { isValidNewPassword } from '../utils/validators.js';

const INPUT_CLASS =
  'w-full px-3.5 py-2.5 rounded-xl border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#0b110e] text-sm';
const LABEL_CLASS = 'block text-xs font-semibold mb-1.5 text-slate-600 dark:text-slate-300';

function PasswordField({ id, label, autoComplete, value, onInput }) {
  return (
    <div>
      <label htmlFor={id} class={LABEL_CLASS}>
        {label}
      </label>
      <input
        id={id}
        name={id}
        type="password"
        autoComplete={autoComplete}
        required
        value={value}
        onInput={(e) => onInput(e.target.value)}
        class={INPUT_CLASS}
      />
    </div>
  );
}

export function ForcePasswordChangeModal() {
  const [currentPassword, setCurrentPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState('');

  const handleSubmit = async (e) => {
    e.preventDefault();
    if (!isValidNewPassword(newPassword)) {
      setError(t.value('passwordTooShort'));
      return;
    }
    if (newPassword !== confirmPassword) {
      setError(t.value('passwordMismatch'));
      return;
    }
    setError('');
    setSubmitting(true);
    try {
      await changePassword(currentPassword, newPassword);
      pushToast(t.value('passwordChanged'), 'info');
    } catch (err) {
      setError(err.message);
      setSubmitting(false);
    }
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="force-password-title"
      class="fixed inset-0 z-50 bg-black/70 flex items-center justify-center p-4"
    >
      <form
        onSubmit={handleSubmit}
        class="w-full max-w-md max-h-[90dvh] overflow-y-auto rounded-2xl bg-white dark:bg-[#111a15] border border-slate-200 dark:border-emerald-950/70 shadow-2xl p-5 sm:p-6 space-y-4"
      >
        <div class="flex items-center gap-3 min-w-0">
          <div class="w-10 h-10 rounded-2xl bg-brand-500 text-white flex items-center justify-center shadow shrink-0">
            <KeyRound class="w-5 h-5" />
          </div>
          <div class="min-w-0">
            <h2 id="force-password-title" class="text-base font-bold text-slate-900 dark:text-white">
              {t.value('forcePwTitle')}
            </h2>
            <p class="text-xs text-slate-500 dark:text-slate-400">{t.value('forcePwDesc')}</p>
          </div>
        </div>

        <PasswordField
          id="force-current-password"
          label={t.value('currentPasswordLabel')}
          autoComplete="current-password"
          value={currentPassword}
          onInput={setCurrentPassword}
        />
        <PasswordField
          id="force-new-password"
          label={t.value('newPasswordLabel')}
          autoComplete="new-password"
          value={newPassword}
          onInput={setNewPassword}
        />
        <PasswordField
          id="force-confirm-password"
          label={t.value('confirmPasswordLabel')}
          autoComplete="new-password"
          value={confirmPassword}
          onInput={setConfirmPassword}
        />

        {error && (
          <div
            role="alert"
            class="p-3 rounded-xl bg-rose-500/10 border border-rose-500/30 text-xs font-medium text-rose-600 dark:text-rose-400"
          >
            {error}
          </div>
        )}

        <div class="flex items-center gap-2">
          <button
            type="submit"
            disabled={submitting}
            class="h-10 flex-1 px-4 rounded-xl text-sm font-semibold bg-brand-500 text-white hover:bg-brand-600 transition-colors disabled:opacity-60 cursor-pointer"
          >
            {submitting ? t.value('changingPassword') : t.value('changePasswordBtn')}
          </button>
          <button
            type="button"
            onClick={logout}
            class="h-10 inline-flex items-center gap-2 px-4 rounded-xl text-sm font-medium text-rose-600 dark:text-rose-400 hover:bg-rose-500/10 transition-colors cursor-pointer"
          >
            <LogOut class="w-4 h-4 shrink-0" />
            <span>{t.value('logout')}</span>
          </button>
        </div>
      </form>
    </div>
  );
}
