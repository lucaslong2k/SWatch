export function CircularGaugeCard({
  title,
  percent = 0,
  centerLabel,
  centerSublabel = '',
  subtitle,
  badge,
  colorMode = 'threshold',
}) {
  const clamped = Number.isFinite(percent) ? Math.min(100, Math.max(0, percent)) : 0;
  const radius = 44;
  const circumference = 2 * Math.PI * radius;
  const dashOffset = circumference * (1 - clamped / 100);

  let strokeColor = '#10b981';
  let badgeTone =
    'bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 border-emerald-500/25';

  if (colorMode === 'camera') {
    if (clamped >= 100) {
      strokeColor = '#10b981';
      badgeTone =
        'bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 border-emerald-500/25';
    } else if (clamped > 0) {
      strokeColor = '#f59e0b';
      badgeTone =
        'bg-amber-500/10 text-amber-700 dark:text-amber-300 border-amber-500/25';
    } else {
      strokeColor = '#f43f5e';
      badgeTone =
        'bg-rose-500/10 text-rose-700 dark:text-rose-300 border-rose-500/25';
    }
  } else if (clamped > 85) {
    strokeColor = '#f43f5e';
    badgeTone = 'bg-rose-500/10 text-rose-700 dark:text-rose-300 border-rose-500/25';
  } else if (clamped >= 70) {
    strokeColor = '#f59e0b';
    badgeTone =
      'bg-amber-500/10 text-amber-700 dark:text-amber-300 border-amber-500/25';
  }

  return (
    <div class="p-4 sm:p-5 rounded-2xl border border-slate-200 dark:border-emerald-950/60 bg-white dark:bg-[#111a15] flex items-center gap-4 shadow-sm min-w-0">
      <div class="relative w-16 h-16 sm:w-20 sm:h-20 shrink-0 flex items-center justify-center">
        <svg viewBox="0 0 110 110" class="w-16 h-16 sm:w-20 sm:h-20 -rotate-90" aria-hidden="true">
          <circle
            cx="55"
            cy="55"
            r={radius}
            fill="none"
            strokeWidth="10"
            class="stroke-slate-200 dark:stroke-slate-800"
          />
          <circle
            cx="55"
            cy="55"
            r={radius}
            fill="none"
            strokeWidth="10"
            strokeLinecap="round"
            stroke={strokeColor}
            strokeDasharray={circumference}
            strokeDashoffset={dashOffset}
            class="transition-[stroke-dashoffset] duration-500 ease-out"
          />
        </svg>
        <div class="absolute inset-0 flex flex-col items-center justify-center text-center leading-tight pointer-events-none">
          <span class="text-xs sm:text-sm font-bold text-slate-900 dark:text-white tabular-nums">{centerLabel}</span>
          {centerSublabel && (
            <span class="text-[10px] text-slate-400 font-medium">{centerSublabel}</span>
          )}
        </div>
      </div>

      <div class="min-w-0 flex-1 space-y-1.5">
        <div class="text-xs font-semibold text-slate-500 dark:text-slate-400 truncate">
          {title}
        </div>
        <div class="text-xs font-medium text-slate-800 dark:text-slate-200 break-words leading-snug tabular-nums">
          {subtitle || '—'}
        </div>
        {badge && (
          <div class="pt-0.5 max-w-full">
            <span
              class={`inline-flex items-center max-w-full truncate px-2 py-0.5 rounded-full text-[11px] font-semibold border tabular-nums ${badgeTone}`}
            >
              {badge}
            </span>
          </div>
        )}
      </div>
    </div>
  );
}
