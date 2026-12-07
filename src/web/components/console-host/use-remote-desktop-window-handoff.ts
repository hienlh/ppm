/**
 * The Remote Desktop box's side of moving its session to a separate browser window
 * (`lib/remote-desktop-window-handoff.ts` explains the record and the messages).
 *
 * In PPM's own windows (`holder: false`) it answers whether the session is held elsewhere, so the
 * box shows that instead of connecting; in the separate window (`holder: true`) it keeps the
 * record and gives the session up when asked to bring it back.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import {
  HOLDER_REFRESH_MS, THIS_WINDOW_ID, clearHolder, liveHolder, openHandoffChannel, openRemoteDesktopWindow,
  parseHandoffMessage, readHolderRaw, writeHolder, type HandoffMessage,
} from "@/lib/remote-desktop-window-handoff";

/** `open`: another window holds the session. `closed`: it did, and was closed since.
 *  `returned`: (separate window only) the session went back to PPM's window. */
export type ElsewhereState = "open" | "closed" | "returned" | null;

export interface RemoteDesktopWindowHandoff {
  elsewhere: ElsewhereState;
  /** Opens the separate window from a click; false when the browser blocked it. */
  popOut: () => boolean;
  /** Asks the separate window to give the session up, then connects here. */
  bringBack: () => void;
  /** Brings the separate window to the front; absent when this window did not open it. */
  showOther?: () => void;
}

function post(channel: BroadcastChannel | null, message: HandoffMessage): void {
  try { channel?.postMessage(message); } catch { /* channel closed */ }
}

export function useRemoteDesktopWindowHandoff({ holder }: { holder: boolean }): RemoteDesktopWindowHandoff {
  const [elsewhere, setElsewhere] = useState<ElsewhereState>(() =>
    holder ? null : liveHolder(readHolderRaw(), THIS_WINDOW_ID, Date.now()) ? "open" : null);
  const [opened, setOpened] = useState<Window | null>(null);
  const channelRef = useRef<BroadcastChannel | null>(null);

  useEffect(() => {
    const channel = openHandoffChannel();
    channelRef.current = channel;
    if (!channel) return;
    channel.onmessage = (ev: MessageEvent) => {
      const m = parseHandoffMessage(ev.data);
      if (!m || m.id === THIS_WINDOW_ID) return;
      if (holder) {
        // A newer separate window (a restored browser session, a bookmark, a duplicated tab)
        // takes over: this one steps aside rather than both taking the session from each other.
        if (m.type === "opened") { setElsewhere("open"); return; }
        if (m.type !== "take-back") return;
        if (clearHolder(THIS_WINDOW_ID)) post(channel, { type: "closed", id: THIS_WINDOW_ID });
        setElsewhere("returned");
        // Only a window a script opened may close itself; one opened by hand stays, saying why.
        try { window.close(); } catch { /* stays open */ }
        return;
      }
      if (m.type === "opened") setElsewhere("open");
      else if (m.type === "closed") setElsewhere((s) => (s === "open" ? "closed" : s));
    };
    return () => { channel.close(); channelRef.current = null; };
  }, [holder]);

  // The separate window holds the session from the moment it loads until it goes away or steps
  // aside. `closed` goes out only while the record is still this window's: one stepping aside for
  // a newer window must not tell the others the session is free.
  useEffect(() => {
    if (!holder || elsewhere) return;
    writeHolder(THIS_WINDOW_ID);
    post(channelRef.current, { type: "opened", id: THIS_WINDOW_ID });
    const refresh = setInterval(() => writeHolder(THIS_WINDOW_ID), HOLDER_REFRESH_MS);
    const leave = () => {
      if (clearHolder(THIS_WINDOW_ID)) post(channelRef.current, { type: "closed", id: THIS_WINDOW_ID });
    };
    window.addEventListener("pagehide", leave);
    return () => {
      clearInterval(refresh);
      window.removeEventListener("pagehide", leave);
      leave();
    };
  }, [holder, elsewhere]);

  // A window this one opened can be watched directly: closing it (or a crash, which sends no
  // `pagehide`) shows here within a second.
  useEffect(() => {
    if (!opened || elsewhere !== "open") return;
    const t = setInterval(() => {
      if (opened.closed) { setElsewhere("closed"); setOpened(null); }
    }, 1_000);
    return () => clearInterval(t);
  }, [opened, elsewhere]);

  const popOut = useCallback(() => {
    const w = openRemoteDesktopWindow();
    if (!w) return false;
    // This box unmounts its viewer now, which closes its connection before the new window
    // opens one: the host never sees two sessions from this browser.
    setOpened(w);
    setElsewhere("open");
    return true;
  }, []);

  const bringBack = useCallback(() => {
    post(channelRef.current, { type: "take-back", id: THIS_WINDOW_ID });
    // A holder that died without `pagehide` (a crashed page) never clears its record: drop it
    // here, or every box opened in the next minute and a half would step aside for nobody.
    // Said for it too, since a live holder that finds its record gone sends no `closed` itself.
    const stale = liveHolder(readHolderRaw(), THIS_WINDOW_ID, Date.now());
    if (stale && clearHolder(stale.id)) post(channelRef.current, { type: "closed", id: stale.id });
    setOpened(null);
    setElsewhere(null);
  }, []);

  const showOther = useCallback(() => { try { opened?.focus(); } catch { /* gone */ } }, [opened]);

  return { elsewhere, popOut, bringBack, showOther: opened && !opened.closed ? showOther : undefined };
}
