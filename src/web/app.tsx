import { openWaitingFromAddress } from "@/hooks/use-url-sync";
import { isMinimalTab } from "@/lib/minimal-mode";
import { useEffect, useState, useCallback, useRef, lazy, Suspense } from "react";
import { Toaster } from "@/components/ui/sonner";
import { TooltipProvider } from "@/components/ui/tooltip";
import { PanelLayout } from "@/components/layout/panel-layout";
import { TabPool } from "@/components/layout/tab-pool";
import { Sidebar } from "@/components/layout/sidebar";
import { StatusBar } from "@/components/layout/status-bar";
import { WindowLayer } from "@/components/floating-window/window-layer";
import { AssistantSideDock } from "@/components/assistant/assistant-side-dock";
import { useToastPositionClearOfConsoleHost } from "@/components/console-host/console-host-frame-presence";
import { TaskSheetHost } from "@/components/ppm-tasks/mobile/task-sheet-host";
import { CLOSE_NAVIGATION } from "@/lib/ppm-tasks/close-navigation";
import { MobileNav } from "@/components/layout/mobile-nav";
import { MobileDrawer } from "@/components/layout/mobile-drawer";
import { ProjectBottomSheet } from "@/components/layout/project-bottom-sheet";
import { LoginScreen } from "@/components/auth/login-screen";
import { useProjectStore, resolveOrder } from "@/stores/project-store";
import { useTabStore } from "@/stores/tab-store";
import { hydrateWorkspaceFromServer } from "@/stores/panel-utils";
import { useSettingsStore, type SidebarActiveTab } from "@/stores/settings-store";
import { useTheme } from "@/theme/use-theme";
import { initShikiThemeSync } from "@/theme/adapters/shiki-adapter";
import { initMonacoThemeSync } from "@/theme/adapters/monaco-adapter";
import { getAuthToken } from "@/lib/api-client";
import { hydrateProjectCache, peekLastProjectRef } from "@/lib/browser-cache/project-cache-hydration";
// Registers the slash-list hydrator before boot hydration runs; the chat tab that
// otherwise loads this module sits in a lazy chunk.
import "@/lib/slash-items-cache";
import { RulesChangeViewerHost } from "@/components/assistant/cards/rules-change-viewer-host";
import { useUrlSync, parseUrlState, autoOpenFromUrl, openAssistantFromAddress, openCardFileFromAddress, openRulesChangeFromAddress, openFileBrowserFromAddress, openSettingsFromAddress, openVaultFromAddress, requestTurnJumpFromUrl, openConsoleHostEnrolFromAddress } from "@/hooks/use-url-sync";
import { addressWithoutEnrolLink, relayEnrolLinkFromAddress } from "@/remote-viewer/console-host/console-host-enrol-link";
import { vaultLinkFromSearch } from "@/lib/vault-deep-link";
import { settingsLinkFromSearch } from "@/lib/settings-deep-link";
import { useGlobalKeybindings } from "@/hooks/use-global-keybindings";
import { useNotificationBadge } from "@/hooks/use-notification-badge";
import { useWakeLock } from "@/hooks/use-wake-lock";
import { useTabPrefetch } from "@/hooks/use-tab-prefetch";
import { useFileIndexInvalidation } from "@/hooks/use-file-index-invalidation";
import { useUiPreload } from "@/hooks/use-ui-preload";
import { useGlobalEvents } from "@/hooks/use-global-events";
import { usePresenceHeartbeat } from "@/hooks/use-presence-heartbeat";
import { useServerReload } from "@/hooks/use-server-reload";
import { useNotificationClicks } from "@/hooks/use-notification-clicks";
import { runExtensionDeepLink, takeDeepLinkFromLocation } from "@/lib/extension-deep-link-runner";
import { CommandPalette } from "@/components/layout/command-palette";
import { ComparePicker } from "@/components/editor/compare-picker";
import { DbLoginDialogHost } from "@/components/database/db-login/db-login-dialog";
import { TabCloseConfirmHost } from "@/components/layout/tab-close-confirm-dialog";
import { StructureSaveHost } from "@/components/database/table-editor/structure-save-host";
import { GridSaveHost } from "@/components/database/grid/grid-save-host";
import { OPEN_NAVIGATION } from "@/components/database/db-sidebar-reveal";
import { NamedTunnelSetupPopup } from "@/components/tunnels/named-tunnel/named-tunnel-setup-popup";
import { ImageOverlay } from "@/components/shared/image-overlay";
import { DiagramOverlay } from "@/components/shared/diagram-overlay";
import { BackgroundOutputPanel } from "@/components/chat/background-output-panel";
import { ConnectionLostOverlay } from "@/components/shared/connection-lost-overlay";
import { ExtensionQuickPick } from "@/components/extensions/extension-quickpick";
import { ExtensionInputBox } from "@/components/extensions/extension-inputbox";
import { ExtensionComposer } from "@/components/extensions/extension-composer";
import { useExtensionWs } from "@/hooks/use-extension-ws";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { UploadProgressPanel } from "@/components/os-explorer/upload/upload-progress-panel";
import { cn } from "@/lib/utils";
import { isRecoveryReloadPending } from "@/lib/chunk-recovery";
import { OnboardingRoot } from "@/components/onboarding/onboarding-root";

// Lazy: the explorer feature (views, actions, skins, icon map) is the same heavy bundle the
// desktop floating window already keeps out of the initial chunk (see `WINDOW_CONTENT`) —
// a static import here would pull all of it into every user's boot, mobile or not.
const MobileExplorerSheet = lazy(() =>
  import("@/components/os-explorer/mobile/mobile-explorer-sheet").then((m) => ({ default: m.MobileExplorerSheet })),
);
const AgentSessionSheet = lazy(() =>
  import("@/components/chat/agent-session-sheet").then((m) => ({ default: m.AgentSessionSheet })),
);
const RemoteDesktopMobileSheet = lazy(() =>
  import("@/components/remote-desktop/remote-desktop-mobile-sheet").then((m) => ({ default: m.RemoteDesktopMobileSheet })),
);

type AuthState = "checking" | "authenticated" | "unauthenticated";

export function App() {
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  useFileIndexInvalidation();
  const [authState, setAuthState] = useState<AuthState>("checking");
  const isMobileViewport = useIsMobile();
  // Moves to a corner clear of the Console Host's framed page while one is on screen.
  const toastPosition = useToastPositionClearOfConsoleHost(isMobileViewport ? "top-center" : "bottom-left");
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [drawerTab, setDrawerTab] = useState<SidebarActiveTab | undefined>();
  const [projectSheetOpen, setProjectSheetOpen] = useState(false);

  // Something outside the drawer wants a section of it on screen — the connection tab, once it
  // has saved, shows the new connection in the Database section.
  useEffect(() => {
    const open = (e: Event) => {
      const tab = (e as CustomEvent<{ tab?: SidebarActiveTab }>).detail?.tab;
      if (!tab) return;
      setDrawerTab(tab);
      setDrawerOpen(true);
    };
    window.addEventListener(OPEN_NAVIGATION, open);
    return () => window.removeEventListener(OPEN_NAVIGATION, open);
  }, []);
  // A task's sheet turned into a full-screen tab on a phone: the drawer it was opened from closes.
  useEffect(() => {
    const close = () => { setDrawerOpen(false); setDrawerTab(undefined); };
    window.addEventListener(CLOSE_NAVIGATION, close);
    return () => window.removeEventListener(CLOSE_NAVIGATION, close);
  }, []);

  const [mountedProjects, setMountedProjects] = useState<Set<string>>(
    () => new Set(["__global__"]),
  );
  // Resolves the active theme from the store and applies CSS vars to <html>.
  useTheme();
  // Subscribe to themes without downloading either editor engine at startup.
  useEffect(() => {
    initShikiThemeSync();
    initMonacoThemeSync();
  }, []);
  const deviceName = useSettingsStore((s) => s.deviceName);
  const fetchProjects = useProjectStore((s) => s.fetchProjects);
  const fetchServerInfo = useSettingsStore((s) => s.fetchServerInfo);
  const activeProject = useProjectStore((s) => s.activeProject);

  // Capture URL state on mount — before any effect can overwrite it
  const initialUrlRef = useRef(parseUrlState());
  // Read at mount, before anything rewrites the address for the tabs it opens.
  const initialVaultLinkRef = useRef(vaultLinkFromSearch(window.location.search));
  const initialSettingsLinkRef = useRef(settingsLinkFromSearch(window.location.search));
  const initialEnrolLinkRef = useRef(relayEnrolLinkFromAddress(window.location.search, window.location.hash));
  // The code leaves the address bar at once, not after the projects load: a failed load or a reload
  // would otherwise keep it there. The link itself waits in the ref until Remote Desktop can open.
  useEffect(() => {
    if (initialEnrolLinkRef.current) window.history.replaceState(null, "", addressWithoutEnrolLink(window.location.href));
  }, []);
  // A notification's link to an extension command or panel; run once, after the boot project.
  const [bootDeepLink] = useState(takeDeepLinkFromLocation);
  const bootDeepLinkRanRef = useRef(false);

  // Fetch server info on mount (before auth — shown on login screen) and
  // again once authenticated: the pre-auth call has no token on a fresh
  // origin (e.g. new tunnel URL), so the auth-gated settings endpoints
  // (theme, ui-prefs) 401 and would otherwise never be restored.
  const isAuthenticated = authState === "authenticated";
  useEffect(() => {
    fetchServerInfo();
  }, [fetchServerInfo, isAuthenticated]);

  // Auth check on mount
  useEffect(() => {
    async function checkAuth() {
      const token = getAuthToken();

      // If no token stored, try without auth (server may have auth disabled)
      try {
        const headers: HeadersInit = {};
        if (token) headers["Authorization"] = `Bearer ${token}`;

        const res = await fetch("/api/auth/check", { headers });
        const json = await res.json();

        if (json.ok) {
          await fetchServerInfo();
          setAuthState("authenticated");
        } else {
          setAuthState("unauthenticated");
        }
      } catch {
        // Network error — try to proceed if no auth required
        setAuthState("unauthenticated");
      }
    }

    checkAuth();
  }, []);

  // URL sync — keeps browser URL in sync with active project/tab
  useUrlSync();

  // Global keyboard shortcuts (Shift+Shift → command palette, Alt+[/] → cycle tabs)
  const { paletteOpen, paletteInitialQuery, closePalette } = useGlobalKeybindings();

  // Notification badge — syncs document.title + favicon with unread count
  useNotificationBadge();

  // Screen wake lock — keeps a propped-up tablet lit while any turn is running
  useWakeLock();

  // Auto-reload when server restarts (clears SW cache first)
  useServerReload();

  // A click on a push notification opens its session in this window
  useNotificationClicks(authState === "authenticated");

  // Extension WS bridge — connects to /ws/extensions for UI updates (only after auth)
  useExtensionWs(authState === "authenticated" && !minimalMode);

  // App-wide event bus — owns file watching + cross-cutting broadcasts so they do
  // not depend on a chat tab being mounted.
  useGlobalEvents(authState === "authenticated", activeProject?.name);

  // Real input anywhere in this document counts toward core's presence tracker, throttled to
  // one send per minute — a signal to pause/not-propose a run, never a permission to spend.
  usePresenceHeartbeat(authState === "authenticated");

  // Warm a few recent chat tabs during idle time (desktop only). Tabs mount
  // lazily, so this trades a little background work for instant tab switching.
  useTabPrefetch(authState === "authenticated" && !minimalMode);

  // Load every tab's and window's code during idle time (desktop or Wi-Fi), so the
  // first one of each kind opens without waiting on its chunk or a spinner.
  useUiPreload(authState === "authenticated" && !minimalMode);

  // Warn before closing browser tab (prevents accidental Ctrl+W)
  useEffect(() => {
    if (authState !== "authenticated") return;
    const handler = (e: BeforeUnloadEvent) => {
      // Except when the app is reloading itself out of a missing chunk. This
      // fires from `vite:preloadError`, before the throw unmounts anything, so
      // the guard is still installed — and "Leave site?" in front of an
      // automatic recovery is a question the user cannot answer usefully.
      if (isRecoveryReloadPending()) return;
      e.preventDefault();
    };
    window.addEventListener("beforeunload", handler);
    return () => window.removeEventListener("beforeunload", handler);
  }, [authState]);

  // Load keybindings after auth confirmed (must not call ApiClient before auth)
  useEffect(() => {
    if (authState !== "authenticated") return;
    import("@/stores/keybindings-store").then(({ useKeybindingsStore }) => {
      useKeybindingsStore.getState().loadFromServer();
    });
    // Server-persisted project switcher prefs (sort mode + recent open-times)
    useProjectStore.getState().hydrateUiPrefs();
  }, [authState]);

  // Start warming the last-active project's cache as early as possible —
  // before fetchProjects() even resolves — using the {name, path} this
  // browser remembered from its previous visit. A first-ever visit (or a URL
  // pointing at a different project than the remembered one) has nothing to
  // go on yet; hydration for it starts once switchProject runs below instead.
  useEffect(() => {
    if (authState !== "authenticated") return;
    const urlState = initialUrlRef.current;
    const cachedRef = peekLastProjectRef();
    if (cachedRef && (!urlState.projectName || urlState.projectName === cachedRef.name)) {
      void hydrateProjectCache(cachedRef);
    }
  }, [authState]);

  // Fetch projects after auth, then restore workspace + URL
  useEffect(() => {
    if (authState !== "authenticated") return;

    fetchProjects().then(async () => {
      const urlState = initialUrlRef.current;
      const { projects, customOrder } = useProjectStore.getState();
      // An Assistant address (`/assistant?session=…`, a Telegram "Open in PPM" or a notification)
      // names no project: the Assistant opens over whichever one is on screen, so it opens even
      // when there is none.
      const openAssistantFromUrl = () => {
        if (urlState.waiting) openWaitingFromAddress(urlState.waiting);
        if (urlState.assistant) openAssistantFromAddress(urlState.assistant);
        // A `/files?path=` address opens the file browser the same way: over whatever is on screen.
        if (urlState.filesPath) openFileBrowserFromAddress(urlState.filesPath);
        // A `/card-file/<id>` address (a Telegram card's file link) opens that file in a tab.
        if (urlState.cardFileId) openCardFileFromAddress(urlState.cardFileId);
        // A `/rules-change/<card id>` address (a Telegram rules card too long to approve there) opens that card.
        if (urlState.rulesChangeCardId) openRulesChangeFromAddress(urlState.rulesChangeCardId);
        // ?openVault=<id> (a vault card's Telegram notice): Settings → Vault, on that item.
        const vaultLink = initialVaultLinkRef.current;
        initialVaultLinkRef.current = null;
        if (vaultLink) openVaultFromAddress(vaultLink);
        // ?openSettings=<category> (the Assistant's link to a field it may not fill, a Telegram card).
        const settingsLink = initialSettingsLinkRef.current;
        initialSettingsLinkRef.current = null;
        if (settingsLink) openSettingsFromAddress(settingsLink);
        // ?consoleHostEnrol=relay#code=… (an enrolment QR code): Remote Desktop, ready to enrol.
        const enrolLink = initialEnrolLinkRef.current;
        initialEnrolLinkRef.current = null;
        if (enrolLink) openConsoleHostEnrolFromAddress(enrolLink);
      };
      if (projects.length === 0) {
        openAssistantFromUrl();
        return;
      }

      // URL project takes priority, then fall back to first sorted project
      let target = urlState.projectName
        ? projects.find((p) => p.name === urlState.projectName)
        : undefined;
      if (!target) {
        target = resolveOrder(projects, customOrder)[0];
      }
      if (!target) { openAssistantFromUrl(); return; }

      // Hydrate server workspace into localStorage BEFORE activating project.
      // setActiveProject triggers switchProject which creates an empty layout
      // with a new timestamp if localStorage is empty (new tunnel/device).
      await hydrateWorkspaceFromServer(target.name);

      useProjectStore.getState().setActiveProject(target);

      // Switch panel layout to target project BEFORE opening URL tabs.
      // Without this, autoOpenFromUrl creates tabs in the __global__ layout
      // which get lost when the switchProject effect fires after render.
      useTabStore.getState().switchProject(target.name);

      openAssistantFromUrl();
      // Auto-open target tab from URL (type-based)
      if (urlState.tabType && (!useSettingsStore.getState().minimalMode || (isMinimalTab(urlState.tabType)))) {
        autoOpenFromUrl(urlState.tabType, urlState.tabIdentifier, target!.name);
        // A turn link: the chat just opened shows that turn once it has loaded.
        requestTurnJumpFromUrl(urlState, target!.name);
      }
      // ?openTask=<id> (Telegram's "Open in PPM" on a task card): the task's own tab, then the
      // address is left without it so a reload does not open it again.
      if (urlState.openTask && (!useSettingsStore.getState().minimalMode || isMinimalTab("task"))) {
        autoOpenFromUrl("task", urlState.openTask, target!.name);
        const url = new URL(window.location.href);
        url.searchParams.delete("openTask");
        window.history.replaceState(null, "", url.pathname + url.search + url.hash);
      }
      // Legacy: ?openChat= query param
      if (urlState.openChat) {
        autoOpenFromUrl("chat", urlState.openChat, target!.name);
        const url = new URL(window.location.href);
        url.searchParams.delete("openChat");
        window.history.replaceState(null, "", url.pathname);
      }
    }).finally(() => {
      // After the project is restored, so a panel opens in that project's layout, not __global__.
      if (!bootDeepLink || bootDeepLinkRanRef.current) return;
      bootDeepLinkRanRef.current = true;
      void runExtensionDeepLink(bootDeepLink);
    });
  }, [authState, fetchProjects, bootDeepLink]);

  // Switch project tabs when active project changes.
  // If this browser has no local copy of the project's layout (opened on
  // another device/tunnel, or cache wiped), pull it from the DB first so
  // switchProject — which reads localStorage only — restores the cached tabs
  // instead of an empty workspace. Projects already present locally (incl. the
  // startup project) skip the fetch, avoiding a reload that would clobber
  // freshly URL-opened tabs.
  useEffect(() => {
    const projectName = activeProject?.name ?? "__global__";
    let cancelled = false;
    (async () => {
      const missingLocally =
        projectName !== "__global__" &&
        !localStorage.getItem(`ppm-panels-${projectName}`);
      if (missingLocally) {
        await hydrateWorkspaceFromServer(projectName);
        if (cancelled) return;
      }
      useTabStore.getState().switchProject(projectName);
    })();
    return () => {
      cancelled = true;
    };
  }, [activeProject?.name]);

  // Hydrate unread notification state from server (persisted across refresh / tabs)
  useEffect(() => {
    if (authState !== "authenticated" || !activeProject?.name) return;
    import("@/stores/notification-store").then(({ useNotificationStore }) => {
      useNotificationStore.getState().loadFromServer(activeProject.name);
    });
  }, [authState, activeProject?.name]);

  // Keep-alive: mount workspace on first visit, never unmount
  useEffect(() => {
    const projectName = activeProject?.name ?? "__global__";
    setMountedProjects((prev) => {
      if (prev.has(projectName)) return prev;
      return new Set([...prev, projectName]);
    });
  }, [activeProject?.name]);

  // On initial auth with no project selected, ensure a tab set exists
  useEffect(() => {
    if (authState === "authenticated" && !activeProject) {
      useTabStore.getState().switchProject("__global__");
    }
  }, [authState, activeProject]);

  const handleLoginSuccess = useCallback(() => {
    setAuthState("authenticated");
  }, []);

  if (authState === "checking") {
    return (
      <div className="app-backdrop min-h-dvh flex items-center justify-center">
        <div className="animate-pulse text-text-secondary text-sm">
          Loading...
        </div>
      </div>
    );
  }

  if (authState === "unauthenticated") {
    return <LoginScreen onSuccess={handleLoginSuccess} />;
  }

  const activeProjectName = activeProject?.name ?? "__global__";

  return (
    <TooltipProvider>
      <div className="app-backdrop h-dvh flex flex-col text-foreground overflow-hidden relative">
        {!minimalMode && <>
        {/* Beta ribbon — top-left on desktop, top-right on mobile. Hidden on a phone while the
            Console Host's page is framed under it (globals.css, `data-ppm-floating-chrome`). */}
        <div data-ppm-floating-chrome="" className="fixed z-50 overflow-hidden pointer-events-none max-md:right-0 max-md:top-0 md:left-0 md:top-0 w-10 h-10">
          <div className="absolute flex items-center justify-center max-md:rotate-45 max-md:right-[-18px] max-md:top-[4px] md:-rotate-45 md:left-[-18px] md:top-[4px] w-[60px] bg-warning text-white text-[6px] font-bold leading-none py-[2.5px] shadow-sm">
            BETA
          </div>
        </div>

        {/* Mobile device name badge — floating top-left */}
        {deviceName && (
          <div data-ppm-floating-chrome="" className="md:hidden fixed left-0 top-0 z-50 px-2 py-0.5 bg-primary/80 text-primary-foreground text-[10px] font-medium rounded-br">
            {deviceName}
          </div>
        )}

        </>}
        {/* Main layout */}
        <div className="flex flex-1 overflow-hidden">
          {/* Desktop unified nav rail (wordmark + project switcher + section rail + panel) */}
          {!isMobileViewport && <Sidebar />}

          {/* Everything right of the sidebar: the working row, then the status bar under all of
              it. The bar is a sibling of the row rather than a child of the content area, so it
              also runs under the Assistant's side panel instead of stopping where that begins.
              No overflow is set here: a window hanging off the left must still draw over the
              sidebar, and the outer row clips at the viewport. */}
          <div className="flex-1 min-w-0 flex flex-col">
            <div className="flex flex-1 min-h-0">
              {/* Content area — keep-alive per project. `relative` is the positioning context
                  the floating window layer measures and clamps its windows against. Only the
                  vertical axis is clipped: a window dragged left hangs over the sidebar instead
                  of being cut off at its edge, which read as the window sliding under it. The
                  row above still clips at the viewport, and `min-w-0` keeps the flex sizing the
                  old `overflow-hidden` gave. */}
              <div className="relative flex-1 min-w-0 flex flex-col overflow-x-visible overflow-y-clip">
                {[...mountedProjects].map((projectName) => (
                  <div
                    key={projectName}
                    className={cn(
                      "flex-1 overflow-hidden pb-12 md:pb-0",
                      activeProjectName !== projectName && "hidden",
                    )}
                  >
                    <PanelLayout projectName={projectName} />
                  </div>
                ))}
                {/* TabPool renders all tab components persistently and portals them into panel slots.
                    Placed after PanelLayout so slot refs are registered before portals render. */}
                <TabPool />
                {/* Floating windows — desktop only, self-gated; covers the working area, which
                    ends above the status bar. */}
                <WindowLayer />
                <RulesChangeViewerHost />
              </div>
              {/* The PPM Assistant's side panel: beside the working area, never over it (desktop only).
                  It must stay the content area's next sibling: it measures that element. */}
              {!minimalMode && <AssistantSideDock />}
            </div>
            {/* Desktop status bar — full width of everything right of the sidebar.
                Self-gated to desktop via `hidden md:flex`. */}
            {!minimalMode && <StatusBar />}
          </div>
        </div>

        {/* Mobile bottom nav */}
        <MobileNav
          onMenuPress={() => setDrawerOpen(true)}
          onProjectsPress={() => setProjectSheetOpen(true)}
        />

        {/* Mobile drawer overlay */}
        <MobileDrawer
          isOpen={drawerOpen}
          onClose={() => { setDrawerOpen(false); setDrawerTab(undefined); }}
          initialTab={drawerTab}
        />

        {/* Mobile project bottom sheet */}
        <ProjectBottomSheet
          isOpen={projectSheetOpen}
          onClose={() => setProjectSheetOpen(false)}
        />
        {!minimalMode && <>
        <OnboardingRoot
          paletteOpen={paletteOpen}
          navigationOpen={drawerOpen || projectSheetOpen}
          openProjects={() => setProjectSheetOpen(true)}
          openNavigation={(tab) => { setDrawerTab(tab); setDrawerOpen(true); }}
          closeNavigation={() => { setDrawerOpen(false); setProjectSheetOpen(false); }}
        />

        {/* Command palette (Shift+Shift) */}
        <CommandPalette open={paletteOpen} onClose={closePalette} initialQuery={paletteInitialQuery} />

        {/* Compare Files picker (Mod+Alt+D, palette, context menus) — singleton */}
        <ComparePicker />

        {/* Database Log In, for a connection that keeps no password — singleton */}
        <DbLoginDialogHost />
        <StructureSaveHost />
        <GridSaveHost />

        {/* Mobile full-screen file explorer sheet — lazy + self-gated, loads nothing until opened */}
        <Suspense fallback={null}>
          <MobileExplorerSheet />
        </Suspense>

        {/* Mobile stand-in for the agent-session window, which WindowLayer never renders below md */}


        {/* Mobile full-screen remote-desktop viewer — same reason as AgentSessionSheet above */}
        <Suspense fallback={null}>
          <RemoteDesktopMobileSheet />
        </Suspense>

        {/* Named-tunnel first-run setup popup — hidden unless auth is on, mode is
            still quick and the user has not dismissed it (or a cert needs renewal) */}
        <NamedTunnelSetupPopup />

        </>}
        <Suspense fallback={null}>
          <AgentSessionSheet />
        </Suspense>
        {/* Phone: a task opened from anywhere shows in a bottom sheet (no windows below md) */}
        <TaskSheetHost />

        <TabCloseConfirmHost />

        {/* Global image lightbox */}
        <ImageOverlay />

        {/* Global diagram lightbox (mermaid) */}
        <DiagramOverlay />

        {/* Global background-command output panel */}
        <BackgroundOutputPanel />

        {/* Extension modals (QuickPick, InputBox, Composer) */}
        {!minimalMode && <><ExtensionQuickPick /><ExtensionInputBox /><ExtensionComposer /></>}

        {/* Connection lost overlay — shown when API unreachable for >15s */}
        <ConnectionLostOverlay />

        {/* Explorer upload progress — bottom-right card (desktop) or pill + sheet (mobile) */}
        {!minimalMode && <UploadProgressPanel />}

        {/* Toast notifications. Bottom-left collides with the mobile dock's
            terminal toolbar — a toast lands directly on the buttons that raised
            it — so phones get them out of the thumb zone instead. */}
        <Toaster
          position={toastPosition}
          closeButton
          toastOptions={{
            className: "bg-surface border-border text-foreground",
          }}
        />
      </div>
    </TooltipProvider>
  );
}
