/**
 * The viewer's settings on a page that has no PPM settings store — the console host's own page.
 * Kept in that origin's `localStorage` as a convenience (nothing here is secret), read once when
 * the hook mounts and never at import, and every access guarded: a private window or blocked
 * storage just means defaults.
 */
import { useCallback, useMemo, useState } from "react";
import { parseQualityChoice, type QualityChoice } from "../../../shared/remote-desktop-quality";
import { clampCustomFps, clampCustomQualityPercent } from "../../../shared/remote-desktop-custom-quality";
import { clampCustomScale, parseViewStyle, type ViewStyle } from "../remote-desktop-view-style";
import { parseCursorSize, type RemoteDesktopCursorSize } from "../remote-desktop-cursor-size";
import type { RemoteViewerSettings } from "../remote-viewer-contract";
import type { RemoteDesktopInputMode } from "../remote-desktop-touch-gesture-tracker";
import { parseTouchInputMode, parseViewerScreenChoice, type ViewerScreenChoice } from "../remote-viewer-screen-choice";

const KEY = "ppm-console-host.viewer-settings";

interface Stored {
  statsVisible: boolean;
  viewStyle: ViewStyle;
  customScale: number;
  clipboardSync: boolean;
  qualityChoice: QualityChoice;
  customQualityPercent: number;
  customFps: number;
  customQualityMore: boolean;
  cursorSize: RemoteDesktopCursorSize;
  touchInputMode: RemoteDesktopInputMode;
  viewerScreen: ViewerScreenChoice;
}

function load(): Stored {
  let raw: Partial<Record<keyof Stored, unknown>> = {};
  try { raw = JSON.parse(localStorage.getItem(KEY) ?? "{}") ?? {}; } catch { /* defaults */ }
  return {
    statsVisible: raw.statsVisible === true,
    viewStyle: parseViewStyle(raw.viewStyle),
    customScale: clampCustomScale(typeof raw.customScale === "number" ? raw.customScale : 100),
    clipboardSync: raw.clipboardSync !== false,
    qualityChoice: parseQualityChoice(raw.qualityChoice),
    customQualityPercent: clampCustomQualityPercent(typeof raw.customQualityPercent === "number" ? raw.customQualityPercent : 50, raw.customQualityMore === true),
    customFps: clampCustomFps(typeof raw.customFps === "number" ? raw.customFps : 30),
    customQualityMore: raw.customQualityMore === true,
    cursorSize: parseCursorSize(raw.cursorSize),
    touchInputMode: parseTouchInputMode(raw.touchInputMode),
    viewerScreen: parseViewerScreenChoice(raw.viewerScreen),
  };
}

export function useLocalViewerSettings(): RemoteViewerSettings & {
  setQualityChoice: (c: QualityChoice) => void;
  setCustomQuality: (percent: number, fps: number) => void;
} {
  const [s, setS] = useState<Stored>(load);
  const update = useCallback((patch: Partial<Stored>) => {
    setS((prev) => {
      const next = { ...prev, ...patch };
      try { localStorage.setItem(KEY, JSON.stringify(next)); } catch { /* kept for this visit only */ }
      return next;
    });
  }, []);
  return useMemo(() => ({
    ...s,
    toggleStats: () => update({ statsVisible: !s.statsVisible }),
    setViewStyle: (viewStyle) => update({ viewStyle }),
    setCustomScale: (customScale) => update({ customScale: clampCustomScale(customScale) }),
    setClipboardSync: (clipboardSync) => update({ clipboardSync }),
    setCustomQualityMore: (customQualityMore) => update({ customQualityMore }),
    setCursorSize: (cursorSize) => update({ cursorSize }),
    setTouchInputMode: (touchInputMode) => update({ touchInputMode }),
    setViewerScreen: (viewerScreen) => update({ viewerScreen }),
    setQualityChoice: (qualityChoice) => update({ qualityChoice }),
    setCustomQuality: (percent, fps) => update({
      qualityChoice: "custom",
      customQualityPercent: clampCustomQualityPercent(percent, s.customQualityMore),
      customFps: clampCustomFps(fps),
    }),
  }), [s, update]);
}
