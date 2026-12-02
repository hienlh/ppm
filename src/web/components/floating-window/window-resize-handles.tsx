/**
 * The eight invisible grab strips around a window. Corners sit on top of the edges, matching
 * the hit areas desktop window managers use.
 *
 * A window at this size can be reached with a finger — a tablet past the `md` breakpoint gets
 * the desktop layer — and a 6 px strip is far below any touch target, so the grab areas grow
 * on coarse pointers. They are transparent, so nothing about the window's look changes.
 *
 * Double-clicking a strip stretches the window to the layer's edge on that side, as macOS
 * does (see `window-edge-expand.ts`).
 *
 * Some windows frame another site's page that refuses clicks while anything of the embedding
 * page is drawn over it (Chromium's visibility tracking counts transparent elements too). Their
 * strips lie wholly outside the window, so nothing of the window's own overlaps its content.
 */

import { useMediaQuery } from "@/hooks/use-media-query";
import { RESIZE_HANDLES, type ResizeHandle } from "./window-geometry";

type HandleBinder = (handle: ResizeHandle) => Record<string, unknown>;

export interface HandleSizes {
  edge: number;
  corner: number;
}

export const MOUSE_SIZES: HandleSizes = { edge: 6, corner: 12 };
export const TOUCH_SIZES: HandleSizes = { edge: 12, corner: 20 };

/** Window kinds whose grab strips lie outside the window rather than across its border. */
export const OUTSIDE_GRAB_KINDS: ReadonlySet<string> = new Set(["remote-desktop"]);

const CURSORS: Record<ResizeHandle, string> = {
  n: "cursor-n-resize",
  s: "cursor-s-resize",
  e: "cursor-e-resize",
  w: "cursor-w-resize",
  ne: "cursor-ne-resize",
  nw: "cursor-nw-resize",
  se: "cursor-se-resize",
  sw: "cursor-sw-resize",
};

/**
 * Absolute placement per handle, expressed in the same units the frame uses. Each strip is
 * centred on its border, so half of the extra width grows outwards and half inwards — the
 * window's own border never moves. With `outside`, edges run the full side just beyond the
 * border and corners sit diagonally beyond the corner, none reaching inside.
 */
export function styleFor(handle: ResizeHandle, sizes: HandleSizes, outside = false): React.CSSProperties {
  const corner = handle.length === 2;
  const s: React.CSSProperties = { position: "absolute", touchAction: "none", zIndex: 1 };
  if (outside) {
    const reach = corner ? sizes.corner : sizes.edge;
    if (handle.includes("n")) s.top = -reach;
    if (handle.includes("s")) s.bottom = -reach;
    if (handle.includes("w")) s.left = -reach;
    if (handle.includes("e")) s.right = -reach;
    if (corner) {
      s.width = sizes.corner;
      s.height = sizes.corner;
    } else if (handle === "n" || handle === "s") {
      s.left = 0;
      s.right = 0;
      s.height = sizes.edge;
    } else {
      s.top = 0;
      s.bottom = 0;
      s.width = sizes.edge;
    }
    return s;
  }
  if (handle.includes("n")) s.top = -sizes.edge / 2;
  if (handle.includes("s")) s.bottom = -sizes.edge / 2;
  if (handle.includes("w")) s.left = -sizes.edge / 2;
  if (handle.includes("e")) s.right = -sizes.edge / 2;
  if (corner) {
    s.width = sizes.corner;
    s.height = sizes.corner;
    return s;
  }
  // Edge strips stop short of the corners so the corner handles keep their full hit area.
  if (handle === "n" || handle === "s") {
    s.left = sizes.corner;
    s.right = sizes.corner;
    s.height = sizes.edge;
  } else {
    s.top = sizes.corner;
    s.bottom = sizes.corner;
    s.width = sizes.edge;
  }
  return s;
}

export function WindowResizeHandles({ bind, onExpand, outside = false }: {
  bind: HandleBinder;
  /** Keep every strip outside the window's border (see `OUTSIDE_GRAB_KINDS`). */
  outside?: boolean;
  /**
   * Double-click on a strip: stretch that edge (or both edges of a corner) to the layer's
   * edge. `bothSides` is true while Alt/Option is held, which stretches the opposite edge too.
   */
  onExpand?: (handle: ResizeHandle, bothSides: boolean) => void;
}) {
  const coarsePointer = useMediaQuery("(pointer: coarse)");
  const sizes = coarsePointer ? TOUCH_SIZES : MOUSE_SIZES;
  return (
    <>
      {RESIZE_HANDLES.map((handle) => (
        <div
          key={handle}
          {...bind(handle)}
          // A double-click is two taps; the drag recogniser ends each one without moving the
          // window, so the browser's own dblclick is what reports it.
          onDoubleClick={onExpand ? (e) => {
            e.preventDefault();
            e.stopPropagation();
            onExpand(handle, e.altKey);
          } : undefined}
          data-resize-handle={handle}
          aria-hidden
          className={CURSORS[handle]}
          style={styleFor(handle, sizes, outside)}
        />
      ))}
    </>
  );
}
