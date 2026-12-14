import { useEffect, useRef } from "react";
import { focusSettingsField } from "@/lib/settings-field-focus";
import { useTabStore, type Tab, type TabType } from "@/stores/tab-store";
import { deriveTabId } from "@/stores/panel-utils";
import { tabSessionId } from "@/lib/tab-session-id";
import { useWindowStore } from "@/components/floating-window/window-store";
import { openSettings } from "@/components/settings/open-settings";
import { waitingLink, type WaitingTarget } from "@/components/assistant/waiting/window-model";
import { openWaitingWindow } from "@/components/assistant/waiting/open-waiting-window";
import { openAssistant } from "@/components/assistant/open-assistant";
import { isAssistantProject } from "../../shared/assistant-project";
import { assistantLinkFromLocation, type AssistantDeepLink } from "@/lib/assistant-deep-link";
import { addressWithoutVaultLink, type VaultDeepLink } from "@/lib/vault-deep-link";
import { addressWithoutSettingsLink, type SettingsDeepLink } from "@/lib/settings-deep-link";
import { ASSISTANT_SETTINGS_TABS, resolveSettingsLink, useAssistantSettingsTab } from "@/components/settings/assistant-settings-tab-store";
import { useVaultFocusStore } from "@/stores/vault-focus-store";
import { isMobileDevice } from "@/hooks/use-is-mobile";
import { isValidDesignSlug } from "../../services/design/design-slug";
import { designTabMetadata } from "@/lib/design/design-tab-metadata";
import { dbObjectTabTitle, dbTabMetadataFromId, targetOf } from "@/lib/db-tabs";
import { canonicalSessionId, useChatJumpStore } from "@/stores/chat-jump-store";
import { TURN_ID_RE } from "../../shared/session-turn-ids";
import { fileBrowserPathFromLocation } from "../../shared/file-browser-target";
import { cardFileIdFromLocation } from "../../shared/card-files";
import { openCardFile } from "@/components/assistant/cards/open-card-file";
import { useRulesChangeViewer } from "@/stores/rules-change-viewer-store";
import { rulesChangeCardIdFromLocation } from "../../shared/rules-change-review";
import { openFileBrowserAt } from "@/lib/file-browser-locate";
import { openRemoteDesktop } from "@/components/remote-desktop/open-remote-desktop";
import { addressWithoutEnrolLink, holdEnrolCode, type EnrolLink } from "@/remote-viewer/console-host/console-host-enrol-link";

// ---------------------------------------------------------------------------
// URL state types
// ---------------------------------------------------------------------------

export interface UrlState {
  waiting?: WaitingTarget | null;
  projectName: string | null;
  tabType: TabType | null;
  tabIdentifier: string | null;
  openChat: string | null;
  /**
   * An address that opens the PPM Assistant (`/assistant?session=…`, or the older
   * `/project/__assistant__?openChat=…`), and the session it names. Never a project to open.
   */
  assistant: AssistantDeepLink | null;
  /** A chat URL's `?turn=`: the turn a turn link points at, when it is a turn id at all. */
  turnId?: string | null;
  /**
   * `?openTask=<id>` on a project address (Telegram's "Open in PPM" on a task card): the task to
   * open in its tab once the project is open, when it is a task id at all.
   */
  openTask?: string | null;
  /**
   * `/files?path=<path>` (a Telegram link, a notification): the folder or file to open the OS
   * file browser at, over whichever project is on screen. Never a project to open.
   */
  filesPath?: string | null;
  /** `/card-file/<id>` (a report card's file, from Telegram or the card): the viewer opens over the app. */
  cardFileId?: string | null;
  /** `/rules-change/<card id>` (a Telegram rules card too long to approve there): that card opens over the app. */
  rulesChangeCardId?: string | null;
}

/** A task id as the server mints them (`TASK_ID_PATTERN` in the task routes). */
const TASK_ID_RE = /^[0-9a-f-]{8,64}$/i;

const VALID_TAB_TYPES: TabType[] = [
  "terminal", "chat", "editor", "database", "db-structure", "db-sql", "sqlite",
  "git-diff", "settings",
  "extension", "group", "design", "assistant", "waiting", "task",
];

// ---------------------------------------------------------------------------
// Parse URL → state
// ---------------------------------------------------------------------------

/**
 * `decodeURIComponent` throws `URIError` on a percent that is not an escape —
 * a hand-edited address, a truncated share link, a `%` in a branch name that
 * was never encoded. Thrown from here it reaches the root and unmounts the app,
 * so a mistyped URL would blank the page instead of just not resolving to a tab.
 */
function decodePathSegment(segment: string): string {
  try {
    return decodeURIComponent(segment);
  } catch {
    return segment;
  }
}

/**
 * Parse the current URL (or the one given, such as a notification's) to extract project
 * name and tab info.
 * Format: /project/{name}/{tabType}/{...identifier}
 */
export function parseUrlState(location: Pick<Location, "pathname" | "search"> = window.location): UrlState {
  const path = location.pathname;
  const params = new URLSearchParams(location.search);
  const openChat = params.get("openChat");
  const waiting = waitingLink(path, location.search);
  if (waiting) return { projectName: null, tabType: null, tabIdentifier: null, openChat: null, assistant: null, waiting };

  // The Assistant's virtual project is never a workspace to open, whatever an address says:
  // an address naming it opens the Assistant instead, and its `openChat` is the Assistant's.
  const assistant = assistantLinkFromLocation(path, location.search);
  if (assistant) return { projectName: null, tabType: null, tabIdentifier: null, openChat: null, assistant };
  const filesPath = fileBrowserPathFromLocation(path, location.search);
  if (filesPath) return { projectName: null, tabType: null, tabIdentifier: null, openChat: null, assistant: null, filesPath };
  const cardFileId = cardFileIdFromLocation(path);
  if (cardFileId) return { projectName: null, tabType: null, tabIdentifier: null, openChat: null, assistant: null, cardFileId };
  const rulesChangeCardId = rulesChangeCardIdFromLocation(path);
  if (rulesChangeCardId) return { projectName: null, tabType: null, tabIdentifier: null, openChat: null, assistant: null, rulesChangeCardId };

  const match = path.match(/^\/project\/([^/]+)(?:\/([^/]+)(\/.*)?)?/);
  if (!match) return { projectName: null, tabType: null, tabIdentifier: null, openChat, assistant: null };

  const projectName = decodePathSegment(match[1]!);
  const rawType = match[2] ?? null;
  const rawIdentifier = match[3] ? match[3].slice(1) : null; // strip leading /

  // Legacy fallback: /project/{name}/tab/{tabId}
  if (rawType === "tab") {
    return { projectName, tabType: null, tabIdentifier: null, openChat, assistant: null };
  }

  const tabType = VALID_TAB_TYPES.includes(rawType as TabType) ? (rawType as TabType) : null;
  const turn = tabType === "chat" ? params.get("turn") : null;
  const turnId = turn && TURN_ID_RE.test(turn) ? turn : null;
  const task = params.get("openTask");
  const openTask = task && TASK_ID_RE.test(task) ? task : null;

  return {
    projectName, tabType, tabIdentifier: rawIdentifier, openChat, assistant: null,
    ...(turnId ? { turnId } : {}), ...(openTask ? { openTask } : {}),
  };
}

/**
 * A turn link opened directly: once its chat tab is open, ask it to show the turn, and take
 * `?turn=` off the address so a reload of the page does not jump again.
 */
export function requestTurnJumpFromUrl(state: UrlState, projectName: string): void {
  if (state.tabType !== "chat" || !state.turnId || !state.tabIdentifier) return;
  const sessionId = buildMetadataFromUrl("chat", state.tabIdentifier, projectName)?.sessionId;
  if (typeof sessionId !== "string") return;
  useChatJumpStore.getState().jump({ sessionId: canonicalSessionId(sessionId), turnId: state.turnId });
  const url = new URL(window.location.href);
  url.searchParams.delete("turn");
  window.history.replaceState(null, "", url.pathname + url.search + url.hash);
}

// ---------------------------------------------------------------------------
// Build URL from state
// ---------------------------------------------------------------------------

/**
 * Build URL path from project name and deterministic tab ID.
 */
export function buildUrl(projectName: string | null, tabId: string | null): string {
  if (!projectName || projectName === "__global__" || isAssistantProject(projectName)) return "/";

  let url = `/project/${encodeURIComponent(projectName)}`;
  if (!tabId) return url;

  // Strip panel suffix (@panel-xxx) — not meaningful in URLs
  const atIdx = tabId.indexOf("@");
  const cleanId = atIdx !== -1 ? tabId.slice(0, atIdx) : tabId;

  // tabId format: "type:identifier" or "type" (singletons)
  const colonIdx = cleanId.indexOf(":");
  if (colonIdx === -1) {
    // Singleton: git-graph, settings
    url += `/${cleanId}`;
  } else {
    const type = cleanId.slice(0, colonIdx);
    const identifier = cleanId.slice(colonIdx + 1);
    // Real slashes — no encoding for paths. Only encode special URL chars.
    url += `/${type}/${identifier.replace(/[?#]/g, encodeURIComponent)}`;
  }
  return url;
}

// ---------------------------------------------------------------------------
// Tab ID reconstruction from URL
// ---------------------------------------------------------------------------

/** Reconstruct deterministic tab ID from parsed URL */
export function tabIdFromUrl(tabType: TabType, tabIdentifier: string | null): string {
  if (!tabIdentifier) return tabType; // singleton
  return `${tabType}:${tabIdentifier}`;
}

/**
 * The tab id a URL is built from. A chat tab keeps the id of the session it was opened with
 * when its session is switched in place, so its URL names the session it shows now — otherwise
 * a reload, or a link copied from the address bar, opens the conversation it used to hold.
 */
export function urlTabId(tab: Tab): string {
  return tab.type === "chat" && tabSessionId(tab) ? deriveTabId("chat", tab.metadata) : tab.id;
}

/**
 * The tab a URL names, if the focused panel has it open. A chat URL naming a session is left to
 * `openTab`, which matches on the session each tab holds now, in every panel: the id derived
 * from the URL can belong to a tab whose session was switched in place to another one.
 */
function openTabForUrl(tabType: TabType, tabIdentifier: string | null): Tab | undefined {
  if (tabType === "chat" && buildMetadataFromUrl(tabType, tabIdentifier, "")?.sessionId) return undefined;
  const expectedId = tabIdFromUrl(tabType, tabIdentifier);
  return useTabStore.getState().tabs.find((t) => t.id === expectedId);
}

// ---------------------------------------------------------------------------
// Auto-open tab from URL
// ---------------------------------------------------------------------------

export function buildMetadataFromUrl(
  type: TabType, identifier: string | null, projectName: string,
): Record<string, unknown> | null {
  switch (type) {
    case "editor": return identifier ? { filePath: identifier, projectName } : null;
    case "chat": {
      if (!identifier) return null;
      const slashIdx = identifier.indexOf("/");
      const rawSessionId = slashIdx === -1 ? identifier : identifier.slice(slashIdx + 1);
      const providerId = slashIdx === -1 ? undefined : identifier.slice(0, slashIdx);
      // Validate UUID format — short/random IDs from tab derivation must not be used as session IDs
      const isUuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(rawSessionId);
      const sessionId = isUuid ? rawSessionId : undefined;
      return { ...(sessionId && { sessionId }), ...(providerId && { providerId }), projectName };
    }
    case "terminal": return { terminalIndex: parseInt(identifier ?? "1", 10), projectName };
    case "git-diff": return identifier ? { filePath: identifier, projectName } : null;
    case "settings": return {};
    // The id names the table and where it is; the tab reads the connection's name and engine itself.
    case "database":
    case "db-structure":
    case "db-sql":
      return identifier ? dbTabMetadataFromId(type, identifier) : null;
    case "sqlite": return identifier ? { filePath: identifier, projectName } : null;
    case "extension": return identifier ? { viewType: identifier, projectName } : null;
    case "group": return identifier ? { groupId: identifier, projectName } : null;
    // The URL names the design only. The provider is resolved by the design tab itself,
    // among the providers that can carry design instructions, which is why it is pending.
    case "design": return isValidDesignSlug(identifier)
      ? designTabMetadata({ projectName, designSlug: identifier })
      : null;
    // A task named by the address opens kept, not as a preview: someone asked for it.
    case "task": return identifier && TASK_ID_RE.test(identifier) ? { taskId: identifier, projectName } : null;
    default: return null;
  }
}

function buildTitleFromUrl(type: TabType, identifier: string | null): string {
  switch (type) {
    case "editor": return identifier?.split("/").pop() ?? "File";
    case "chat": return "Chat";
    case "terminal": return `Terminal ${identifier ?? "1"}`;
    case "git-diff": return identifier?.split("/").pop() ?? "Diff";
    case "settings": return "Settings";
    case "database":
    case "db-structure":
    case "db-sql": {
      const m = identifier ? dbTabMetadataFromId(type, identifier) : null;
      const name = (m?.tableName ?? m?.objectName) as string | undefined;
      return name ? dbObjectTabTitle(targetOf(m ?? undefined), undefined, name) : "Database";
    }
    case "sqlite": return identifier?.split("/").pop() ?? "SQLite";
    case "extension": {
      if (!identifier) return "Extension";
      // "git-graph" → "Git Graph"
      return identifier.split("-").map(w => (w[0]?.toUpperCase() ?? "") + w.slice(1)).join(" ");
    }
    case "group": return "Group";
    case "design": return "Design";
    case "task": return "Task";
    default: return type;
  }
}

/**
 * Settings has no desktop tab — it opens as its own floating window — and the Assistant opens
 * in a window too, so a URL naming either has to go through the same router every other entry
 * point uses.
 *
 * The wait matters: `restoreAll` REPLACES the window map when the desktop layer mounts, so a
 * window opened before that runs is silently discarded and the URL looks like it did nothing.
 * This is reachable in practice because the URL open happens inside async project resolution,
 * which can beat the layer's layout effect. Mobile needs no wait — it gets a tab, and the
 * window layer never mounts (so `restored` would never flip and this would hang).
 */
function onceWindowLayerIsReady(open: () => void): void {
  if (isMobileDevice() || useWindowStore.getState().restored) {
    open();
    return;
  }
  const unsubscribe = useWindowStore.subscribe((state) => {
    if (!state.restored) return;
    unsubscribe();
    open();
  });
}

/**
 * Opens the Assistant an address asked for, on the session it names, over whichever project is
 * on screen — never as a chat of some project. The address itself is dropped: it names no
 * workspace, so the workspace's own address takes over from here.
 */
/**
 * Opens Settings → Vault on the item an address names (`/?openVault=<id>`, a vault card's Telegram
 * notice). The parameter is dropped from the address first, so a reload does not open it again.
 */
export function openVaultFromAddress(link: VaultDeepLink): void {
  window.history.replaceState(null, "", addressWithoutVaultLink(window.location.href));
  useVaultFocusStore.getState().focus(link.itemId);
  onceWindowLayerIsReady(() => openSettings("vault"));
}

/**
 * Opens the Settings pane an address names (`/?openSettings=<category>`, from the Assistant or a
 * Telegram card). An unknown pane opens nothing; the parameter is dropped either way.
 */
export function openSettingsFromAddress(link: SettingsDeepLink): void {
  window.history.replaceState(null, "", addressWithoutSettingsLink(window.location.href));
  const category = resolveSettingsLink(link.category);
  if (!category) return;
  const tab = ASSISTANT_SETTINGS_TABS.find((t) => t.id === link.assistantTab);
  if (category === "assistant" && tab) useAssistantSettingsTab.getState().setTab(tab.id);
  onceWindowLayerIsReady(() => {
    openSettings(category);
    if (link.field) void focusSettingsField(link.field);
  });
}

/**
 * Opens Remote Desktop for a relay enrolment QR code's link (`/?consoleHostEnrol=relay#code=…`):
 * the code waits for the relay enrol form, and the path chooser takes the relay even where
 * Tailscale is up, since the code is for the relay. The address loses the link first.
 */
export function openConsoleHostEnrolFromAddress(link: EnrolLink): void {
  window.history.replaceState(null, "", addressWithoutEnrolLink(window.location.href));
  holdEnrolCode(link);
  onceWindowLayerIsReady(openRemoteDesktop);
}

export function openAssistantFromAddress(link: AssistantDeepLink): void {
  window.history.replaceState(null, "", "/");
  onceWindowLayerIsReady(() => openAssistant(link));
}

/**
 * Opens the file browser a `/files?path=` address asked for. The path goes through the server's
 * check (`POST /api/fs/locate`) like every other way in, so a link to a private store or a
 * missing path shows why instead of opening. The address names no workspace, so it is dropped.
 */
export function openFileBrowserFromAddress(path: string): void {
  window.history.replaceState(null, "", "/");
  onceWindowLayerIsReady(() => void openFileBrowserAt(path));
}

/**
 * Opens the report-card file a `/card-file/<id>` address names (the link on a Telegram card) in its
 * tab. The server answers only for a file it copied onto a card, behind the login; the address
 * names no workspace, so it is dropped once the tab is open.
 */
export function openCardFileFromAddress(id: string): void {
  window.history.replaceState(null, "", "/");
  onceWindowLayerIsReady(() => void openCardFile({ id }));
}

/**
 * Opens the rules card a `/rules-change/<card id>` address names (the link on a Telegram card whose
 * change is too long to approve there): the card with the whole change and Approve / Revert, over
 * the app. The address names no workspace, so it is dropped once the card is open.
 */
export function openRulesChangeFromAddress(cardId: string): void {
  window.history.replaceState(null, "", "/");
  useRulesChangeViewer.getState().open(cardId);
}

/** Auto-open or focus a tab based on URL state */
export function openWaitingFromAddress(target: WaitingTarget): void {
  window.history.replaceState(null, "", "/");
  onceWindowLayerIsReady(() => openWaitingWindow(target));
}

export function autoOpenFromUrl(
  tabType: TabType,
  tabIdentifier: string | null,
  projectName: string,
): void {
  if (tabType === "waiting") {
    onceWindowLayerIsReady(() => openWaitingWindow());
    return;
  }
  if (tabType === "settings") {
    onceWindowLayerIsReady(() => openSettings());
    return;
  }
  // The Assistant opens in a window on a desktop, so it waits for the layer the same way.
  // Its address names only the tab (`/assistant`), never a session or its virtual project.
  if (tabType === "assistant") {
    onceWindowLayerIsReady(() => openAssistant());
    return;
  }

  const { setActiveTab, openTab } = useTabStore.getState();

  // Check if tab already exists
  const existing = openTabForUrl(tabType, tabIdentifier);
  if (existing) {
    setActiveTab(existing.id);
    return;
  }

  // Auto-create tab from URL
  const metadata = buildMetadataFromUrl(tabType, tabIdentifier, projectName);
  if (!metadata) return;

  openTab({
    type: tabType,
    title: buildTitleFromUrl(tabType, tabIdentifier),
    projectId: projectName,
    closable: true,
    metadata,
  });
}

// ---------------------------------------------------------------------------
// Hook: sync URL ↔ tab state
// ---------------------------------------------------------------------------

/**
 * Sync tab/project state with browser URL.
 * - On tab/project change → pushState with type-based URL
 * - On popstate (back/forward) → restore/create tab from URL
 */
export function useUrlSync() {
  const activeUrlTabId = useTabStore((s) => {
    const tab = s.tabs.find((t) => t.id === s.activeTabId);
    return tab ? urlTabId(tab) : s.activeTabId;
  });
  const currentProject = useTabStore((s) => s.currentProject);
  const isPopState = useRef(false);

  // Push URL when active tab or project changes
  useEffect(() => {
    if (isPopState.current) {
      isPopState.current = false;
      return;
    }

    const newUrl = buildUrl(currentProject, activeUrlTabId);
    if (window.location.pathname !== newUrl) {
      window.history.pushState(null, "", newUrl);
    }
  }, [activeUrlTabId, currentProject]);

  // Listen for back/forward navigation
  useEffect(() => {
    function handlePopState() {
      const { tabType, tabIdentifier, waiting } = parseUrlState();
      if (waiting) { openWaitingFromAddress(waiting); return; }
      if (!tabType) return;

      isPopState.current = true;
      const existing = openTabForUrl(tabType, tabIdentifier);

      if (existing) {
        useTabStore.getState().setActiveTab(existing.id);
      } else {
        // Auto-open tab on back/forward if it was closed
        const project = useTabStore.getState().currentProject;
        if (project) autoOpenFromUrl(tabType, tabIdentifier, project);
      }
    }

    window.addEventListener("popstate", handlePopState);
    return () => window.removeEventListener("popstate", handlePopState);
  }, []);
}
