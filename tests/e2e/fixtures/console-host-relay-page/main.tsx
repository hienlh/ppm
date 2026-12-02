/**
 * PPM's relay path with nothing around it: the real `ConsoleHostRelayView` the Remote Desktop box
 * renders, so the socket address, PPM's token (read from localStorage, as in the app) and PPM's
 * settings are the production ones. File callbacks are counted on `window` for the e2e to read.
 * `directOrigin` stands in for the service's Tailscale address, which the panel shown on a refusal
 * offers as the way out.
 */
import { createRoot } from "react-dom/client";
import "@fontsource-variable/geist/wght.css";
import "../../../../src/web/console-host-page/console-host.css";
import { ConsoleHostRelayView } from "@/components/console-host/console-host-relay-view";

export const E2E_DIRECT_ORIGIN = "https://console-host-e2e.example.ts.net:8444";

declare global {
  interface Window { __relayFiles: string[]; __relayPulls: number }
}
window.__relayFiles = [];
window.__relayPulls = 0;

createRoot(document.getElementById("root")!).render(
  <ConsoleHostRelayView
    directOrigin={E2E_DIRECT_ORIGIN}
    files={{
      onSendFiles: (files) => { window.__relayFiles.push(...files.map((f) => f.name)); },
      onPullCopiedFiles: () => { window.__relayPulls++; },
    }}
  />,
);
