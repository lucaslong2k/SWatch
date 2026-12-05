export function createSingleFlight(asyncFn) {
  let inFlight = null;
  return (...args) => {
    if (inFlight) return inFlight;
    inFlight = Promise.resolve()
      .then(() => asyncFn(...args))
      .finally(() => {
        inFlight = null;
      });
    return inFlight;
  };
}

export function startVisibilityAwareInterval(
  callback,
  intervalMs,
  { runImmediately = false, refreshOnVisible = true } = {},
) {
  const isHidden = () => typeof document !== 'undefined' && document.hidden === true;

  if (runImmediately && !isHidden()) {
    callback();
  }

  const timer = setInterval(() => {
    if (isHidden()) return;
    callback();
  }, intervalMs);

  let wasHidden = isHidden();
  const onVisibilityChange = () => {
    if (isHidden()) {
      wasHidden = true;
      return;
    }
    if (wasHidden) {
      wasHidden = false;
      if (refreshOnVisible) {
        callback();
      }
    }
  };

  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', onVisibilityChange);
  }

  return () => {
    clearInterval(timer);
    if (typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', onVisibilityChange);
    }
  };
}
