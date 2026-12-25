// Fullscreen helpers shared by live players and Kiosk mode.
// On phones/tablets, entering fullscreen also locks landscape so a camera
// fills the screen the way people naturally hold the device to watch video;
// leaving fullscreen releases the lock. Desktop is left untouched.

function isHandheld() {
  if (typeof window === 'undefined') return false;
  const coarse = window.matchMedia?.('(pointer: coarse)')?.matches;
  const smallScreen = Math.min(window.screen?.width || 9999, window.screen?.height || 9999) <= 900;
  return Boolean(coarse && smallScreen);
}

export async function lockLandscapeIfHandheld() {
  if (!isHandheld()) return;
  try {
    await window.screen?.orientation?.lock?.('landscape');
  } catch {
    // Unsupported (e.g. iOS Safari) or rejected: fullscreen still works.
  }
}

export function unlockOrientation() {
  try {
    window.screen?.orientation?.unlock?.();
  } catch {
    // Ignore: nothing was locked.
  }
}

// Request fullscreen for an element, then lock landscape on handhelds.
// Resolves true when fullscreen was entered, false otherwise (caller may
// fall back to expanding the camera inside the grid).
export async function enterFullscreen(el) {
  if (!el?.requestFullscreen) return false;
  try {
    await el.requestFullscreen();
  } catch {
    return false;
  }
  await lockLandscapeIfHandheld();
  return true;
}

export async function exitFullscreen() {
  unlockOrientation();
  if (document.fullscreenElement) {
    try {
      await document.exitFullscreen();
    } catch {
      // Already exiting.
    }
  }
}

// Release the orientation lock whenever fullscreen ends by any route
// (Esc key, browser UI, swipe), not only through our own buttons.
let watcherInstalled = false;
export function watchFullscreenExit() {
  if (watcherInstalled || typeof document === 'undefined') return;
  watcherInstalled = true;
  document.addEventListener('fullscreenchange', () => {
    if (!document.fullscreenElement) unlockOrientation();
  });
}
