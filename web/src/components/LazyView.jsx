import { useEffect, useState } from 'preact/hooks';
import { locale } from '../state/appStore.js';
import { translate } from '../utils/i18n.js';

const resolvedCache = new WeakMap();

export function LazyView({ loader, exportName = 'default', componentProps = {}, fallback = null }) {
  const [Comp, setComp] = useState(() => resolvedCache.get(loader) || null);
  const [loadErr, setLoadErr] = useState(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    const cached = resolvedCache.get(loader);
    if (cached) {
      setComp(() => cached);
      setLoadErr(null);
      return undefined;
    }

    let active = true;
    setComp(null);
    setLoadErr(null);

    Promise.resolve()
      .then(() => loader())
      .then((mod) => {
        if (!active) return;
        const Resolved =
          exportName === 'default'
            ? mod?.default || mod?.[Object.keys(mod || {})[0]]
            : mod?.[exportName] || mod?.default;
        if (!Resolved) {
          throw new Error(translate(locale.value, 'chunkMissingExportError', { name: exportName }));
        }
        resolvedCache.set(loader, Resolved);
        setComp(() => Resolved);
      })
      .catch((err) => {
        if (active) {
          setLoadErr(err || new Error(translate(locale.value, 'chunkLoadFailed')));
        }
      });

    return () => {
      active = false;
    };
  }, [loader, exportName, attempt]);

  if (loadErr) {
    return (
      <div class="p-6 rounded-2xl border border-rose-500/30 bg-rose-500/10 text-center space-y-3">
        <div class="text-xs font-semibold text-rose-700 dark:text-rose-300">
          {translate(locale.value, 'chunkLoadFailed')}
        </div>
        <button
          type="button"
          onClick={() => setAttempt((n) => n + 1)}
          class="h-9 px-4 rounded-xl text-xs font-semibold bg-brand-500 text-white hover:bg-brand-600 cursor-pointer"
        >
          {translate(locale.value, 'retryBtn')}
        </button>
      </div>
    );
  }

  if (!Comp) {
    return (
      fallback || (
        <div class="py-12 text-center text-xs text-slate-500 dark:text-slate-400">
          SWatch NVR...
        </div>
      )
    );
  }

  return <Comp {...componentProps} />;
}
