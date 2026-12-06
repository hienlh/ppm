/**
 * PPM's old Remote Desktop viewer with nothing around it: the real desktop viewer
 * (`PpmRemoteDesktopViewer`) or, with `?view=phone`, the real phone viewer, over the real
 * connection hook. The fixture server (`../server.ts`) stands in for the host.
 */
import { Suspense, lazy } from "react";
import { createRoot } from "react-dom/client";
import "@fontsource-variable/geist/wght.css";
import "./legacy-page.css";
import { PpmRemoteDesktopViewer } from "@/components/remote-desktop/remote-desktop-ppm-desktop-viewer";

const MobileView = lazy(() => import("@/components/remote-desktop/remote-desktop-mobile-view"));
const phone = new URLSearchParams(location.search).get("view") === "phone";

createRoot(document.getElementById("root")!).render(
  <div style={{ position: "fixed", inset: 0, background: "#000" }}>
    {phone
      ? <Suspense fallback={null}><MobileView onClose={() => {}} /></Suspense>
      : <PpmRemoteDesktopViewer />}
  </div>,
);
