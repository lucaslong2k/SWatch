import { MseVideoPlayer } from './MseVideoPlayer.jsx';
import { WhepVideoPlayer } from './WhepVideoPlayer.jsx';
import { t } from '../state/appStore.js';

const GRID_CLASSES = {
  '1x1': 'grid-cols-1',
  '2x2': 'grid-cols-1 md:grid-cols-2',
  '3x3': 'grid-cols-1 sm:grid-cols-2 lg:grid-cols-3',
  '4x4': 'grid-cols-1 sm:grid-cols-2 lg:grid-cols-4',
  '1+5': 'grid-cols-1 sm:grid-cols-3',
};

export function MultiCamGrid({
  cameras,
  layout = '2x2',
  focusedCamId = null,
  onSelectFocus,
  globalStream = 'sub',
  streamSeq = 0,
  transportMode = 'mse',
  whepFallbackMap = {},
  onWhepFallback,
  onWhepModeDetected,
  unmutedCamId = null,
  onToggleMuteCam,
  onExpandCam,
  onOpenPtz,
}) {
  const gridCls = GRID_CLASSES[layout] || GRID_CLASSES['2x2'];
  const isFocus15 = layout === '1+5';
  const compact = layout === '3x3' || layout === '4x4';

  const orderedCameras = (() => {
    if (!isFocus15 || cameras.length <= 1) return cameras;
    const primary = cameras.find((c) => c.id === focusedCamId) || cameras[0];
    const rest = cameras.filter((c) => c.id !== primary.id).slice(0, 5);
    return [primary, ...rest];
  })();

  return (
    <div class={`grid gap-3 ${gridCls}`}>
      {orderedCameras.map((cam, idx) => {
        const isPrimaryFocus = isFocus15 && idx === 0;
        const tileStream = isFocus15 ? (isPrimaryFocus ? 'main' : 'sub') : globalStream;
        const tileCompact = isFocus15 ? !isPrimaryFocus : compact;
        const tileWrapperCls = isPrimaryFocus
          ? 'sm:col-span-2 sm:row-span-2 relative'
          : 'relative';
        const useWhep = transportMode === 'whep' && !whepFallbackMap[cam.id];

        return (
          <div key={`${useWhep ? 'whep' : 'mse'}-${cam.id}`} class={tileWrapperCls}>
            {isFocus15 && !isPrimaryFocus && onSelectFocus && (
              <button
                type="button"
                onClick={() => onSelectFocus(cam.id)}
                class="absolute bottom-2 left-2 z-20 px-2 py-0.5 rounded bg-emerald-600/90 hover:bg-emerald-500 text-white text-[10px] font-semibold shadow cursor-pointer"
              >
                ★ {t.value('focusCameraBtn')}
              </button>
            )}
            {useWhep ? (
              <WhepVideoPlayer
                camera={cam}
                stream={tileStream}
                streamSeq={streamSeq}
                muted={unmutedCamId !== cam.id}
                onToggleMute={() => onToggleMuteCam(cam.id)}
                onExpand={onExpandCam}
                onOpenPtz={onOpenPtz}
                onFallbackMse={onWhepFallback}
                onModeDetected={onWhepModeDetected}
                compact={tileCompact}
              />
            ) : (
              <MseVideoPlayer
                camera={cam}
                stream={tileStream}
                streamSeq={streamSeq}
                muted={unmutedCamId !== cam.id}
                onToggleMute={() => onToggleMuteCam(cam.id)}
                onExpand={onExpandCam}
                onOpenPtz={onOpenPtz}
                compact={tileCompact}
              />
            )}
          </div>
        );
      })}
    </div>
  );
}
