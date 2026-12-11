import { useState } from "react";
import { toast } from "sonner";
import { KeyRound, X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ICON_CONTROL_SIZE, TEXT_BUTTON } from "@/lib/control-size";
import { useSettingsStore } from "@/stores/settings-store";
import { dismissAssistantCard } from "@/lib/assistant-cards-api";
import { applyMcpSignInNoticeResult } from "@/stores/mcp-sign-in-notices-store";
import { mcpSignInBarServers } from "../../../shared/mcp-sign-in-card";
import { McpSignInDialog } from "./mcp-sign-in-dialog";
import { shortMcpServerName } from "./mcp-server-name";

interface McpSignInBarProps {
  /** Servers this chat's Claude subprocess reported as needing a sign-in. */
  needsAuth: string[];
  /**
   * Servers a call of this chat was refused for (open sign-in notices, `mcp-sign-in-notices-store`):
   * shown even when hidden from the bar, so the notice never points at a chat that shows nothing.
   */
  notices?: Array<{ server: string; cardId: string }>;
  projectName?: string;
}

/**
 * A strip above the chat input naming the MCP servers that are configured but unusable
 * until someone signs in, each with a button that does it. Without it the only sign of
 * the problem is Claude saying it cannot reach a tool. Signing in never waits on the user:
 * the bar only says where to do it when they want the server.
 *
 * Hiding it is remembered per server, not per chat: a plugin can ship a dozen connectors
 * nobody means to use, and a bar that returns in every new chat is noise. It shows again
 * only for a server outside the hidden list — or one this chat's call was refused for,
 * whose notice the same button dismisses.
 */
export function McpSignInBar({ needsAuth, notices = [], projectName }: McpSignInBarProps) {
  const [signingIn, setSigningIn] = useState<string | null>(null);
  const hidden = useSettingsStore((s) => s.mcpSignInDismissed);
  const dismissMcpSignIn = useSettingsStore((s) => s.dismissMcpSignIn);
  const shown = mcpSignInBarServers(needsAuth, notices, hidden);

  const hide = () => {
    // Every server shown goes on the hidden list, and the notices behind any of them are
    // dismissed: either alone would leave the bar up while the toast says it is hidden.
    dismissMcpSignIn(shown);
    for (const n of notices.filter((x) => shown.includes(x.server))) {
      dismissAssistantCard(n.cardId)
        .then((res) => applyMcpSignInNoticeResult(res.card))
        .catch(() => { /* answered elsewhere: the card event says so */ });
    }
    toast.info("Sign-in bar hidden", {
      description: "You can still sign in to these MCP servers from AI Resources → MCP. The bar comes back only for a server that is not on this list.",
    });
  };

  // The dialog stays at the same place in the tree whether or not the bar shows: a
  // successful sign-in empties `needsAuth` while the dialog is still open, and remounting
  // it there would start a second sign-in.
  return (
    <>
      {shown.length > 0 && (
        <div className="flex shrink-0 items-center gap-2 border-t border-border bg-surface-elevated/60 px-2 py-1.5 text-xs" data-mcp-sign-in-bar="">
          <KeyRound className="size-3.5 shrink-0 text-warning" />
          <span className="shrink-0 text-text-secondary">
            {shown.length === 1 ? "MCP server needs sign-in:" : "MCP servers need sign-in:"}
          </span>
          <div className="flex min-w-0 flex-1 gap-1.5 overflow-x-auto">
            {shown.map((name) => {
              const refused = notices.some((n) => n.server === name);
              return (
                <button
                  key={name}
                  type="button"
                  onClick={() => setSigningIn(name)}
                  data-mcp-server={name}
                  data-refused={refused ? "" : undefined}
                  className={cn(
                    TEXT_BUTTON,
                    "inline-flex shrink-0 items-center border bg-background font-medium text-text-primary transition-colors can-hover:hover:bg-surface",
                    refused ? "border-warning/60" : "border-border",
                  )}
                  title={refused ? `A call to ${name} was refused: sign in to use it` : `Sign in to ${name}`}
                >
                  {shortMcpServerName(name)}
                </button>
              );
            })}
          </div>
          <button
            type="button"
            onClick={hide}
            className={cn(ICON_CONTROL_SIZE, "flex shrink-0 items-center justify-center rounded text-text-secondary transition-colors can-hover:hover:bg-surface can-hover:hover:text-text-primary")}
            aria-label="Hide these servers"
            title="Hide these servers"
          >
            <X className="size-3.5" />
          </button>
        </div>
      )}
      <McpSignInDialog serverName={signingIn} project={projectName} onClose={() => setSigningIn(null)} />
    </>
  );
}
