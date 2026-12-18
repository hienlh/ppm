/**
 * PPM's side of the shared viewer contract (`@/remote-viewer/remote-viewer-contract`): the
 * viewer's settings come from PPM's device settings store, and what is known about the host
 * from `/capabilities`. The console host page builds the same two objects from its own sources.
 */
import { useMemo } from "react";
import { useSettingsStore } from "@/stores/settings-store";
import { runInTerminal } from "@/lib/run-in-terminal";
import type { RemoteViewerHost, RemoteViewerSettings } from "@/remote-viewer/remote-viewer-contract";
import { useRemoteDesktopReadiness } from "./use-remote-desktop-readiness";
import type { RemoteDesktopDisplayChoice } from "./use-remote-desktop-display-choice";
import { hostFixCommand } from "./remote-desktop-clipboard-notice";

export function usePpmRemoteViewerSettings(): RemoteViewerSettings {
  const statsVisible = useSettingsStore((s) => s.remoteDesktopStatsVisible);
  const toggleStats = useSettingsStore((s) => s.toggleRemoteDesktopStatsVisible);
  const viewStyle = useSettingsStore((s) => s.remoteDesktopViewStyle);
  const setViewStyle = useSettingsStore((s) => s.setRemoteDesktopViewStyle);
  const customScale = useSettingsStore((s) => s.remoteDesktopCustomScale);
  const setCustomScale = useSettingsStore((s) => s.setRemoteDesktopCustomScale);
  const clipboardSync = useSettingsStore((s) => s.remoteDesktopClipboardSync);
  const setClipboardSync = useSettingsStore((s) => s.setRemoteDesktopClipboardSync);
  const qualityChoice = useSettingsStore((s) => s.remoteDesktopQuality);
  const customQualityPercent = useSettingsStore((s) => s.remoteDesktopCustomQualityPercent);
  const customFps = useSettingsStore((s) => s.remoteDesktopCustomFps);
  const customQualityMore = useSettingsStore((s) => s.remoteDesktopCustomQualityMore);
  const setCustomQualityMore = useSettingsStore((s) => s.setRemoteDesktopCustomQualityMore);
  const cursorSize = useSettingsStore((s) => s.remoteDesktopCursorSize);
  const setCursorSize = useSettingsStore((s) => s.setRemoteDesktopCursorSize);
  const touchInputMode = useSettingsStore((s) => s.remoteDesktopTouchInputMode);
  const setTouchInputMode = useSettingsStore((s) => s.setRemoteDesktopTouchInputMode);
  const viewerScreen = useSettingsStore((s) => s.remoteDesktopViewerScreen);
  const setViewerScreen = useSettingsStore((s) => s.setRemoteDesktopViewerScreen);
  return useMemo(() => ({
    statsVisible, toggleStats, viewStyle, setViewStyle, customScale, setCustomScale,
    clipboardSync, setClipboardSync, qualityChoice, customQualityPercent, customFps,
    customQualityMore, setCustomQualityMore, cursorSize, setCursorSize,
    touchInputMode, setTouchInputMode, viewerScreen, setViewerScreen,
  }), [
    statsVisible, toggleStats, viewStyle, setViewStyle, customScale, setCustomScale,
    clipboardSync, setClipboardSync, qualityChoice, customQualityPercent, customFps,
    customQualityMore, setCustomQualityMore, cursorSize, setCursorSize,
    touchInputMode, setTouchInputMode, viewerScreen, setViewerScreen,
  ]);
}

export function usePpmRemoteViewerHost(display: RemoteDesktopDisplayChoice): RemoteViewerHost {
  // One fetch, no polling: the readiness *gate* above already cleared, so nothing here is
  // allowed to block the viewer — it only explains a feature the host cannot offer.
  const { caps } = useRemoteDesktopReadiness(false);
  return useMemo(() => ({
    display,
    codecs: caps?.encoders ?? [],
    hostModes: caps?.resolutions?.modes ?? [],
    canResizeHost: caps?.inputReady ?? false,
    audioReason: caps && !caps.audio.available ? caps.audio.reason : null,
    privacyReason: caps && !caps.privacy.available ? caps.privacy.reason : null,
    privacyCanBlank: caps?.privacy?.canBlank ?? false,
    canShowDesktop: caps?.showDesktop?.available ?? false,
    clipboardFix: caps && !caps.clipboard.available && caps.clipboard.action ? hostFixCommand(caps.clipboard.action) : null,
    onRunCommand: runInTerminal,
  }), [caps, display]);
}
