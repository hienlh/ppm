/**
 * The console host's own page, served by the service on `:8444` from a folder only an
 * administrator can write. Two modes, one viewer:
 *
 * - **standalone** (`/`): opened directly, e.g. before PPM is up after a reboot;
 * - **embedded** (`/embed`): inside PPM's Remote Desktop box. It tells the parent it is `ready`,
 *   accepts nothing from it but `fit`, hands files to it, and turns on the click guard.
 *
 * The page connects to its own origin's `/ws`. Which door that is, the service's own address over
 * Tailscale (`direct`, `:8444`) or the owner's Cloudflare hostname (`tunnel`), the service writes
 * into the page; `console-door.ts` reads it.
 */
import { createRoot } from "react-dom/client";
import { useEffect, useRef, useState } from "react";
// The app's own typeface, self-hosted: a system font stack misses on Linux and Android.
import "@fontsource-variable/geist/wght.css";
import "./console-host.css";
import { ConsoleHostViewer } from "@/remote-viewer/console-host/console-host-viewer";
import { useLocalViewerSettings } from "@/remote-viewer/console-host/use-local-viewer-settings";
import {
  CONSOLE_HOST_MESSAGE_TYPE, FILE_DROP_MESSAGE_TYPE, FILE_PULL_MESSAGE_TYPE, parentOrigin, parseParentIntent, parseParentMessage, postToParent,
} from "./embed-messages";
import { readConsoleDoor } from "./console-door";
import { addressWithoutEnrolLink, holdEnrolCode, parseEnrolLink } from "@/remote-viewer/console-host/console-host-enrol-link";

const door = readConsoleDoor(document);
const embedded = location.pathname.replace(/\/+$/, "").endsWith("/embed") && window.parent !== window;

// Opened from an enrolment QR code (`/#code=…`): the enrol form for this page's door gets the code,
// and the address loses it at once. Never from the embedded page, whose address PPM chose.
if (!embedded) {
  const link = parseEnrolLink(location.search, location.hash);
  if (link) {
    holdEnrolCode({ path: link.path ?? door, code: link.code });
    history.replaceState(null, "", addressWithoutEnrolLink(location.href));
  }
}

function ConsoleHostPage() {
  const settings = useLocalViewerSettings();
  // PPM's admin door says the person just asked for admin screens: sign in with no passkey when offered, Control on.
  const [adminIntent, setAdminIntent] = useState(false);
  // At most one intent per frame load: it signs in by itself once, and a later one asks for nothing more.
  const intentSeen = useRef(false);

  useEffect(() => {
    if (!embedded) return;
    postToParent({ type: CONSOLE_HOST_MESSAGE_TYPE, event: "ready" });
    // `fit` needs no handling beyond being recognised: the frame's own size already drives the
    // layout. Everything else from the parent is ignored by design.
    const onMessage = (ev: MessageEvent) => {
      parseParentMessage(ev, window.parent);
      if (!intentSeen.current && parseParentIntent(ev, window.parent, parentOrigin())) {
        intentSeen.current = true;
        setAdminIntent(true);
      }
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  }, []);

  return (
    <ConsoleHostViewer
      // Always wss on the service, which serves only HTTPS; plain ws only on a loopback test server.
      url={`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/ws`}
      path={door}
      settings={settings}
      embedded={embedded}
      startWithControl={embedded && adminIntent}
      onClose={() => { if (!embedded) window.close(); }}
      files={embedded ? {
        onSendFiles: (files) => postToParent({ type: FILE_DROP_MESSAGE_TYPE, files }),
        onPullCopiedFiles: () => postToParent({ type: FILE_PULL_MESSAGE_TYPE }),
      } : undefined}
    />
  );
}

createRoot(document.getElementById("root")!).render(<ConsoleHostPage />);
