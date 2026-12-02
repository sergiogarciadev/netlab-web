import { useCallback, useState, type PointerEvent as ReactPointerEvent } from 'react';

interface UsePanelResizeOptions {
  initialSize: number;
  minSize: number;
  maxSize: number;
  direction: 'left-edge' | 'right-edge' | 'top-edge';
}

export function usePanelResize({
  initialSize,
  minSize,
  maxSize,
  direction,
}: UsePanelResizeOptions) {
  const [size, setSize] = useState(initialSize);
  const [resizing, setResizing] = useState(false);

  const onPointerDown = useCallback(
    (e: ReactPointerEvent<HTMLDivElement>) => {
      e.preventDefault();
      const startPos = direction === 'top-edge' ? e.clientY : e.clientX;
      const startSize = size;
      setResizing(true);
      document.body.style.userSelect = 'none';
      document.body.style.cursor = direction === 'top-edge' ? 'row-resize' : 'col-resize';

      const onMove = (ev: PointerEvent) => {
        const currentPos = direction === 'top-edge' ? ev.clientY : ev.clientX;
        const delta =
          direction === 'right-edge'
            ? currentPos - startPos
            : startPos - currentPos;
        const next = Math.min(maxSize, Math.max(minSize, startSize + delta));
        setSize(next);
      };

      const onUp = () => {
        setResizing(false);
        document.body.style.userSelect = '';
        document.body.style.cursor = '';
        window.removeEventListener('pointermove', onMove);
        window.removeEventListener('pointerup', onUp);
      };

      window.addEventListener('pointermove', onMove);
      window.addEventListener('pointerup', onUp);
    },
    [size, minSize, maxSize, direction]
  );

  return { size, resizing, onPointerDown };
}
