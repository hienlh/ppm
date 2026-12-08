import { usePanelStore } from "@/stores/panel-store";
import { useMountedTabsStore } from "@/stores/mounted-tabs-store";
import { closeTabsAsked } from "@/stores/tab-close-confirm-store";
import type { Tab } from "@/stores/tab-store";
import { readUiState } from "./assistant-ui/answer-assistant-ui";
import { unsavedWorkReason } from "./assistant-ui/tab-unsaved-work";
import type { UiStateSnapshot } from "./assistant-ui/ui-state-snapshot";
import { chatDraftStorageKey } from "./new-chat-draft-discard";
import { tabSessionId } from "./tab-session-id";
import { deviceLabelFrom } from "./web-push-support";
import { isAssistantProject } from "../../shared/assistant-project";
import { newChatDraftId } from "../../shared/new-chat-draft";
import type { ListedTab, TabCloseResult, TabsCloseRequest, TabsDevice, TabsRequest, TabsResult } from "../../shared/tab-tabs-protocol";

/**
 * Answers the server's `tabs_request` for `list_tabs` and `close_tabs` (`tab-tabs-protocol.ts`):
 * the tabs this device shows, or closing some of them. A close goes through `closeTabsAsked`,
 * the path of a tab's ×, so the layout is saved as when the user closes the tab; a tab that
 * would lose something is never closed and the answer says why. Every request is answered: a
 * silent device would leave the AI waiting for the server's timeout.
 */

export interface TabsChat {
  sessionId: string;
  projectName: string | undefined;
}

/** The tabs a UI snapshot shows, flat, as `list_tabs` reports them. */
export function listedTabs(snapshot: UiStateSnapshot, chatSessionId: string): ListedTab[] {
  const out: ListedTab[] = [];
  for (const panel of snapshot.panels) {
    for (const tab of panel.tabs) {
      const d = tab.details ?? {};
      const text = (v: unknown) => (typeof v === "string" && v ? v : undefined);
      const path = text(d.filePath);
      const sessionId = text(d.sessionId);
      const url = text(d.url);
      out.push({
        id: tab.id,
        type: tab.type,
        title: tab.title,
        project: tab.project,
        active: tab.active,
        focused: tab.active && panel.focused,
        area: panel.area,
        ...(path ? { path } : {}),
        ...(sessionId ? { sessionId } : {}),
        ...(url ? { url } : {}),
        ...(sessionId && chatSessionId && sessionId === chatSessionId ? { thisChat: true as const } : {}),
      });
    }
  }
  return out;
}

/** The draft this browser tab keeps for a chat tab (`use-draft.ts`), when it holds anything. */
function localDraftHoldsText(tab: Pick<Tab, "id" | "metadata">, sessionId: string | undefined): boolean {
  const projectName = typeof tab.metadata?.projectName === "string" ? tab.metadata.projectName : "";
  if (!projectName) return false;
  try {
    const value = JSON.parse(sessionStorage.getItem(chatDraftStorageKey(projectName, tab.id, sessionId ?? null)) ?? "null");
    if (!value || typeof value !== "object") return false;
    return (typeof value.content === "string" && value.content.trim() !== "")
      || (Array.isArray(value.attachments) && value.attachments.length > 0)
      || (value.voice !== null && value.voice !== undefined);
  } catch {
    return false;
  }
}

/** The server's terminal a terminal tab is attached to, as `use-terminal.ts` keeps it. */
function terminalSessionOf(tab: Pick<Tab, "id" | "metadata">): string | undefined {
  try {
    const stored = localStorage.getItem(`ppm:terminal-session:${tab.id}`);
    if (stored) return stored;
  } catch { /* storage blocked */ }
  const meta = tab.metadata?.sessionId;
  return typeof meta === "string" && meta && meta !== "new" ? meta : undefined;
}

/** Why `close_tabs` must leave `tab` open, or null when it may close it. */
export function closeBlocker(
  tab: Pick<Tab, "id" | "type" | "closable" | "metadata">,
  ctx: { chatSessionId: string; busyTerminals: ReadonlySet<string>; drafts: ReadonlySet<string> },
): string | null {
  if (!tab.closable) return "This tab cannot be closed.";
  if (tab.type === "assistant") return "It is the PPM Assistant's tab; only the user closes it.";
  const sessionId = tabSessionId(tab);
  if (sessionId && ctx.chatSessionId && sessionId === ctx.chatSessionId) return "It is the chat that asked; only the user closes it.";
  if (tab.type === "chat" || tab.type === "design") {
    const stored = (sessionId && ctx.drafts.has(sessionId)) || ctx.drafts.has(newChatDraftId(tab.id));
    if (stored || localDraftHoldsText(tab, sessionId)) return "It has a draft message that was not sent.";
  }
  if (tab.type === "terminal") {
    const terminal = terminalSessionOf(tab);
    if (terminal) return ctx.busyTerminals.has(terminal) ? "A command is running in this terminal." : null;
    // A mounted terminal holds a shell whose id this device could not read back (storage blocked): closing it ends that
    // shell, which may be running something. One never mounted has no shell yet.
    return useMountedTabsStore.getState().mounted.has(tab.id) ? "PPM could not tell whether a command runs in this terminal." : null;
  }
  return unsavedWorkReason(tab);
}

function thisDevice(): TabsDevice {
  const nav = typeof navigator === "undefined" ? undefined : navigator;
  const ipadOs = !!nav && nav.platform === "MacIntel" && nav.maxTouchPoints > 1;
  return { label: deviceLabelFrom(nav?.userAgent ?? "", ipadOs), layout: usePanelStore.getState().isMobile() ? "phone" : "desktop" };
}

async function closeTabs(req: TabsCloseRequest, chat: TabsChat): Promise<TabCloseResult[]> {
  const ctx = { chatSessionId: chat.sessionId, busyTerminals: new Set(req.busyTerminals), drafts: new Set(req.drafts) };
  const results: TabCloseResult[] = [];
  for (const tabId of req.tabIds) {
    // Looked up for each id: an earlier close can move focus or empty a panel.
    const panel = usePanelStore.getState().getPanelForTab(tabId);
    const tab = panel?.tabs.find((t) => t.id === tabId);
    if (!panel || !tab) {
      results.push({ tabId, outcome: "not_found" });
      continue;
    }
    const reason = closeBlocker(tab, ctx);
    if (reason) {
      results.push({ tabId, outcome: "skipped", reason });
      continue;
    }
    const closed = await closeTabsAsked([tabId], panel.id);
    const gone = !usePanelStore.getState().getPanelForTab(tabId);
    results.push(closed && gone ? { tabId, outcome: "closed" } : { tabId, outcome: "skipped", reason: "The device kept it open." });
  }
  return results;
}

export async function answerTabsRequest(req: TabsRequest, chat: TabsChat, send: (data: string) => void): Promise<void> {
  const reply = (answer: TabsResult) => send(JSON.stringify(answer));
  const base = { type: "tabs_result" as const, requestId: req.requestId };
  // The PPM Assistant reads and closes tabs through its own screen tools, which ask first.
  if (isAssistantProject(chat.projectName)) {
    reply({ ...base, ok: false, error: "This chat is a PPM Assistant session; its device does not take tab tool requests." });
    return;
  }
  try {
    if (req.op === "list") {
      const snapshot = readUiState();
      reply({
        ...base, ok: true, device: thisDevice(), currentProject: snapshot.currentProject, tabs: listedTabs(snapshot, chat.sessionId),
        ...(snapshot.truncated ? { truncated: snapshot.truncated } : {}),
      });
      return;
    }
    reply({ ...base, ok: true, device: thisDevice(), results: await closeTabs(req, chat) });
  } catch (e) {
    reply({ ...base, ok: false, error: e instanceof Error ? e.message : String(e) });
  }
}
