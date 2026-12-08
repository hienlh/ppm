/**
 * Stands in for PPM's Remote Desktop container on the relay path: the same `ConsoleHostViewer`
 * the container renders, pointed at the mock's relay door, with the file callbacks recorded on
 * `window` for the e2e to read.
 */
import { createRoot } from "react-dom/client";
import "@fontsource-variable/geist/wght.css";
import "../../../../../src/web/console-host-page/console-host.css";
import { ConsoleHostViewer } from "@/remote-viewer/console-host/console-host-viewer";
import { useLocalViewerSettings } from "@/remote-viewer/console-host/use-local-viewer-settings";
import { addressWithoutEnrolLink, holdEnrolCode, relayEnrolLinkFromAddress } from "@/remote-viewer/console-host/console-host-enrol-link";

declare global {
  interface Window { __relayFiles: string[]; __relayPulls: number }
}
window.__relayFiles = [];
window.__relayPulls = 0;

// A relay enrolment QR code's link, read as PPM's app reads it (`openConsoleHostEnrolFromAddress`).
const enrolLink = relayEnrolLinkFromAddress(location.search, location.hash);
if (enrolLink) {
  holdEnrolCode(enrolLink);
  history.replaceState(null, "", addressWithoutEnrolLink(location.href));
}

// PPM's public address as "Add a device" should give it, standing in for an HTTPS name the mock
// cannot serve (`?ppmOrigin=https://…`). Without it the page's own localhost address is used, which
// a passkey cannot be kept on, so the code is shown without a link.
const ppmOrigin = new URLSearchParams(location.search).get("ppmOrigin") ?? undefined;

function RelayPage() {
  const settings = useLocalViewerSettings();
  return (
    <ConsoleHostViewer
      url={`ws://${location.host}/ws/console-host-relay`}
      path="relay"
      escapeRoutes={{ directOrigin: location.origin }}
      addDeviceOrigin={ppmOrigin}
      settings={settings}
      embedded={false}
      files={{
        onSendFiles: (files) => { window.__relayFiles.push(...files.map((f) => f.name)); },
        onPullCopiedFiles: () => { window.__relayPulls++; },
      }}
    />
  );
}

createRoot(document.getElementById("root")!).render(<RelayPage />);
