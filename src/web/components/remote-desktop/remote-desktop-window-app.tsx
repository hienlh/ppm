/**
 * The page a separate Remote Desktop window loads (`/?remoteDesktopWindow=1`, opened by the box's
 * "Open in new window"). Only the Remote Desktop box, filling the window, so it can be moved to
 * another monitor and put in full screen. It is not the app: no projects, no workspace restore,
 * no floating windows (restoring them would bring back a Remote Desktop window that connects on
 * its own), and nothing it does is saved into the main window's layout.
 *
 * It holds the session while it is open (`holderWindow`); PPM's own windows say so instead of
 * connecting, and can bring it back.
 */
import { useCallback, useEffect, useState } from "react";
import { Toaster } from "@/components/ui/sonner";
import { TooltipProvider } from "@/components/ui/tooltip";
import { LoginScreen } from "@/components/auth/login-screen";
import { useSettingsStore } from "@/stores/settings-store";
import { useTheme } from "@/theme/use-theme";
import { getAuthToken } from "@/lib/api-client";
import { ConsoleHostContainer } from "@/components/console-host/console-host-container";
import { RemoteDesktopWarningGate } from "./remote-desktop-warning-gate";
import { RemoteDesktopReadinessGate } from "./remote-desktop-readiness-gate";
import { PpmRemoteViewer } from "./remote-desktop-ppm-viewer";

type AuthState = "checking" | "authenticated" | "unauthenticated";

export default function RemoteDesktopWindowApp() {
  useTheme();
  const fetchServerInfo = useSettingsStore((s) => s.fetchServerInfo);
  const [auth, setAuth] = useState<AuthState>("checking");

  useEffect(() => { document.title = "Remote Desktop — PPM"; }, []);

  // The same check as the app's own boot: the token is this origin's, shared with PPM's window.
  useEffect(() => {
    let live = true;
    (async () => {
      try {
        const token = getAuthToken();
        const res = await fetch("/api/auth/check", { headers: token ? { Authorization: `Bearer ${token}` } : {} });
        const json = (await res.json()) as { ok?: boolean };
        if (!live) return;
        if (json.ok) { await fetchServerInfo(); setAuth("authenticated"); } else setAuth("unauthenticated");
      } catch {
        if (live) setAuth("unauthenticated");
      }
    })();
    return () => { live = false; };
  }, [fetchServerInfo]);

  // Only a window a script opened may close itself; one opened by hand just stays.
  const close = useCallback(() => { try { window.close(); } catch { /* stays open */ } }, []);

  if (auth === "checking") {
    return <div className="flex h-dvh items-center justify-center bg-black text-sm text-white/60">Loading…</div>;
  }
  if (auth === "unauthenticated") return <LoginScreen onSuccess={() => setAuth("authenticated")} />;

  return (
    <TooltipProvider>
      <div className="h-dvh w-full overflow-hidden bg-black text-foreground" data-testid="remote-desktop-window-app">
        <ConsoleHostContainer
          holderWindow
          onClose={close}
          legacy={
            <RemoteDesktopWarningGate onCancel={close}>
              <RemoteDesktopReadinessGate onCancel={close}>
                <PpmRemoteViewer onClose={close} container="window" />
              </RemoteDesktopReadinessGate>
            </RemoteDesktopWarningGate>
          }
        />
        <Toaster position="top-center" closeButton toastOptions={{ className: "bg-surface border-border text-foreground" }} />
      </div>
    </TooltipProvider>
  );
}
