/**
 * PPM's old Remote Desktop viewer with nothing around it: the real viewer (`PpmRemoteViewer`)
 * over the real connection hook. It picks the touch or desktop screen by how the device is
 * driven, so the e2e's phone context (touch, `?view=phone`) gets the phone viewer and its desktop
 * context gets the desktop one; `?view=phone` also hosts it as the full-screen sheet would. The
 * fixture server (`../server.ts`) stands in for the host.
 */
import { Suspense, lazy } from "react";
import { createRoot } from "react-dom/client";
import "@fontsource-variable/geist/wght.css";
import "./legacy-page.css";

const PpmRemoteViewer = lazy(() => import("@/components/remote-desktop/remote-desktop-ppm-viewer"));
const phone = new URLSearchParams(location.search).get("view") === "phone";

createRoot(document.getElementById("root")!).render(
  <div style={{ position: "fixed", inset: 0, background: "#000" }}>
    <Suspense fallback={null}>
      <PpmRemoteViewer onClose={() => {}} container={phone ? "sheet" : "window"} />
    </Suspense>
  </div>,
);
