/**
 * Decides, once per opening, which way Remote Desktop goes (`choosePath`): reads the service's
 * status from PPM, lets the service's own page try to load in a frame for up to three seconds,
 * then reports the outcome to PPM so Settings can count how often the old path was needed.
 *
 * The probing frame is the frame that is shown when it says `ready`: it is not loaded twice.
 *
 * The ordinary door (`door: "ordinary"`) probes nothing: PPM's own viewer opens as soon as the
 * status is read, so a person who needs no admin screen never waits three seconds for the service.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "@/lib/api-client";
import {
  CONSOLE_HOST_DIRECT_PROBE_MS,
  type ConsoleHostOverview,
} from "../../../shared/console-host";
import { choosePath, isStablePasskeyHost, type PathChoice, type RemoteDesktopDoor } from "./console-host-path-choice";
import { embedUrl, isFrameReady } from "./console-host-frame-messages";
import { hasHeldEnrolCode } from "@/remote-viewer/console-host/console-host-enrol-link";

export type ConsoleHostPathState =
  | { phase: "checking"; status: ConsoleHostOverview | null; frameUrl: string | null }
  | { phase: "decided"; status: ConsoleHostOverview | null; frameUrl: string | null; choice: PathChoice };

const UNKNOWN: ConsoleHostOverview = {
  supported: true, service: "error", error: "PPM could not read the service's state",
  paths: { counts: { direct: 0, "direct-window": 0, relay: 0, legacy: 0, blocked: 0 }, fallbacks: 0 },
};

export function useConsoleHostPath(
  frameRef: React.RefObject<HTMLIFrameElement | null>,
  door: RemoteDesktopDoor = "admin",
  ordinaryUnavailable = false,
) {
  const [attempt, setAttempt] = useState(0);
  const [state, setState] = useState<ConsoleHostPathState>({ phase: "checking", status: null, frameUrl: null });
  const reported = useRef<unknown>(null);

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let onMessage: ((ev: MessageEvent) => void) | null = null;
    setState({ phase: "checking", status: null, frameUrl: null });

    const decide = (status: ConsoleHostOverview, directReady: boolean | null, frameUrl: string | null) => {
      if (cancelled) return;
      const choice = choosePath({
        door,
        ordinaryUnavailable,
        supported: status.supported,
        service: status.service,
        directReady,
        pageSecure: window.isSecureContext,
        stableHost: isStablePasskeyHost(window.location.hostname),
        relayEnabled: status.relayEnabled,
        relayCapped: status.relayRights === "user",
      });
      setState({ phase: "decided", status, frameUrl: directReady ? frameUrl : null, choice });
    };

    void (async () => {
      let status: ConsoleHostOverview;
      try {
        status = await api.get<ConsoleHostOverview>("/api/console-host/status");
      } catch {
        status = UNKNOWN;
      }
      if (cancelled) return;
      const origin = status.service === "on" && status.directListening !== false ? status.directOrigin : undefined;
      // The ordinary door needs no probe, unless its viewer cannot work and the service's paths take over.
      const ordinaryOpens = door === "ordinary" && !ordinaryUnavailable;
      // A relay enrolment QR code opened this: its code works on the relay only, so do not let the
      // Tailscale page take the opening.
      if (ordinaryOpens || !origin || hasHeldEnrolCode("relay")) { decide(status, null, null); return; }

      // Let the service's page try; the frame element mounts once `frameUrl` is set.
      const url = embedUrl(origin);
      setState({ phase: "checking", status, frameUrl: url });
      onMessage = (ev: MessageEvent) => {
        if (!isFrameReady(ev, origin, frameRef.current?.contentWindow)) return;
        if (timer) clearTimeout(timer);
        window.removeEventListener("message", onMessage!);
        decide(status, true, url);
      };
      window.addEventListener("message", onMessage);
      timer = setTimeout(() => {
        window.removeEventListener("message", onMessage!);
        decide(status, false, null);
      }, CONSOLE_HOST_DIRECT_PROBE_MS);
    })();

    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
      if (onMessage) window.removeEventListener("message", onMessage);
    };
  }, [attempt, frameRef, door, ordinaryUnavailable]);

  // One report per decision; a failed report never blocks the viewer.
  useEffect(() => {
    // One per decision (each is a new state object): a switch of door, or the ordinary viewer
    // giving up, makes a new one, and the state of the previous decision is never reported again.
    if (state.phase !== "decided" || reported.current === state) return;
    reported.current = state;
    const { path, reason, fallback, countedAs } = state.choice;
    void api.post("/api/console-host/path-used", { path, reason: countedAs ?? reason, fallback }).catch(() => {});
  }, [state]);

  const retry = useCallback(() => setAttempt((n) => n + 1), []);
  return { state, retry };
}
