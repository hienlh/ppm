/**
 * The Assistant: a head (only where no window titlebar carries the name and gear), the chip row,
 * and one stream — the main session's chat with the cards placed among its messages by time, each
 * card that still waits drawn there whole with its buttons. In the footer's context row, the
 * "Waiting on you" chip counts them and jumps the stream to each. Answering a card in your own words puts
 * the reply-to bar where the composer is.
 *
 * The chat is an ordinary `ChatTab` in the virtual `__assistant__` project, embedded under the
 * Assistant tab's own id so the session it runs persists into the tab's metadata. `/clear` and a
 * fork are folded back into this tab, keyed on the tab's chat epoch.
 */
import { useCallback, useEffect, useRef } from "react";
import { Loader2 } from "@/lib/icons";
import { ChatTab, type ChatForkRequest } from "@/components/chat/chat-tab";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { usePanelStore } from "@/stores/panel-store";
import { isWindowPanelId, windowIdFromPanelId } from "@/stores/panel-utils";
import { useWindowStore } from "@/components/floating-window/window-store";
import { isAssistantDockWindow } from "@/lib/assistant-dock-window";
import { useCardReplyStore } from "@/stores/assistant-card-reply-store";
import { CardReplyBar } from "./cards/card-reply-bar";
import { AssistantHead } from "./assistant-head";
import { ManagerChipRow } from "./manager-chip-row";
import { AssistantWaitingChip, AssistantWaitingList } from "./assistant-waiting-cards";
import { useAssistantSessionChoice } from "./use-assistant-session-choice";
import { useAssistantStreamTimeline } from "./use-assistant-stream-timeline";
import { useWaitingCardJump } from "./use-waiting-card-jump";

export const ONE_OFF_LABEL = "One-off session";
export const BACK_TO_MAIN_LABEL = "Back to main";

/**
 * Where the Assistant's tab is drawn: the side panel (a window the app shell draws as a column),
 * a floating window the user popped out (its titlebar carries the head), or the grid.
 */
function usePlacement(tabId: string): "dock" | "window" | "grid" {
  const windowId = usePanelStore((s) => {
    const panel = Object.values(s.panels).find((p) => isWindowPanelId(p.id) && p.tabs.some((t) => t.id === tabId));
    return panel ? windowIdFromPanelId(panel.id) : null;
  });
  const docked = useWindowStore((s) => (windowId ? isAssistantDockWindow(s.windows[windowId]) : false));
  if (!windowId) return "grid";
  return docked ? "dock" : "window";
}

export function AssistantWindowBody({ tabId, metadata }: { tabId: string; metadata: Record<string, unknown> }) {
  const isMobile = useIsMobile();
  const placement = usePlacement(tabId);
  const choice = useAssistantSessionChoice(tabId, metadata);
  const { providers, error, sessionId, providerId, epoch, swap, oneOff, backToMain, followBranch } = choice;
  const timeline = useAssistantStreamTimeline();
  const replying = useCardReplyStore((s) => s.target !== null);
  const closeReply = useCardReplyStore((s) => s.close);
  const root = useRef<HTMLDivElement>(null);
  useWaitingCardJump(root);

  // Reply-to mode belongs to the session it was opened over.
  useEffect(() => { closeReply(); }, [sessionId, closeReply]);

  const handleClear = useCallback((clearedFrom?: string) => swap({ sessionId: undefined, clearedFrom }), [swap]);
  const handleFork = useCallback((fork: ChatForkRequest) => {
    swap({ sessionId: fork.sessionId, providerId: fork.providerId, pendingMessage: fork.pendingMessage });
    followBranch(sessionId, fork.sessionId);
  }, [swap, followBranch, sessionId]);

  let chat: React.ReactNode;
  if (providers && providers.length === 0) {
    // No chat to place the waiting cards in: they are listed under the notice instead.
    chat = (
      <div className="flex h-full flex-col">
        <div className="flex min-h-24 flex-1 items-center justify-center p-4 text-center text-sm text-text-subtle" role="status">
          {error
            ? "Could not load the AI providers. Reopen the Assistant to try again."
            : "No configured AI provider can run the Assistant. Enable Claude or Codex in Settings → AI Provider."}
        </div>
        <AssistantWaitingList />
      </div>
    );
  } else if (!providerId) {
    chat = (
      <div className="flex h-full items-center justify-center gap-2 text-sm text-text-subtle" role="status">
        <Loader2 className="size-4 animate-spin" /> Preparing the Assistant…
      </div>
    );
  } else {
    chat = (
      <ChatTab
        key={epoch}
        tabId={tabId}
        metadata={metadata}
        onNewSession={handleClear}
        onFork={handleFork}
        onBranchSwitch={followBranch}
        timeline={timeline}
        composerOverride={replying ? <CardReplyBar /> : undefined}
        contextChip={<AssistantWaitingChip />}
      />
    );
  }

  return (
    <div ref={root} className="flex h-full min-h-0 flex-col" data-assistant-body="">
      {(isMobile || placement !== "window") && (
        <AssistantHead sessionId={sessionId} placement={isMobile ? "phone" : placement === "dock" ? "dock" : "grid"} />
      )}
      <ManagerChipRow />
      {oneOff && (
        <div className="flex shrink-0 items-center gap-2 border-b border-border bg-accent-wash px-3 text-xs text-text-secondary" data-one-off="">
          <span>{ONE_OFF_LABEL}</span>·
          <button type="button" onClick={backToMain} className="inline-flex min-h-11 items-center font-medium text-primary md:min-h-8">
            {BACK_TO_MAIN_LABEL}
          </button>
        </div>
      )}
      <div className="relative min-h-0 flex-1">{chat}</div>
    </div>
  );
}
