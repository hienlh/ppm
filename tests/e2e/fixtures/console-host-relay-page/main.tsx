/**
 * PPM's relay path with nothing around it: the real `ConsoleHostRelayView` the Remote Desktop box
 * renders, so the socket address, PPM's token (read from localStorage, as in the app) and PPM's
 * settings are the production ones. File callbacks are counted on `window` for the e2e to read.
 */
import { createRoot } from "react-dom/client";
import "@fontsource-variable/geist/wght.css";
import "../../../../src/web/console-host-page/console-host.css";
import { ConsoleHostRelayView } from "@/components/console-host/console-host-relay-view";

declare global {
  interface Window { __relayFiles: string[]; __relayPulls: number }
}
window.__relayFiles = [];
window.__relayPulls = 0;

createRoot(document.getElementById("root")!).render(
  <ConsoleHostRelayView
    files={{
      onSendFiles: (files) => { window.__relayFiles.push(...files.map((f) => f.name)); },
      onPullCopiedFiles: () => { window.__relayPulls++; },
    }}
  />,
);
