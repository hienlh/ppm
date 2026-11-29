/**
 * The small parts every view of a chart node shares — the avatar that says what a node is, the
 * status dot and the state wording — so the tree card, the phone row and the detail panel cannot
 * drift apart.
 */
import { MessageSquare } from "@/lib/icons";
import { cn } from "@/lib/utils";
import type { OrgNode, OrgNodeKind } from "@/lib/org/org-tree";
import type { OrgChatState } from "../../../shared/org";
import { orgIconComponent } from "./org-icons";

const AVATAR_SIZES = { sm: "size-6 rounded-[7px]", md: "size-[30px] rounded-[9px]", lg: "size-11 rounded-[13px]" } as const;
const ICON_SIZES = { sm: "size-3", md: "size-4", lg: "size-5" } as const;

const KIND_STYLE: Record<OrgNodeKind, string> = {
  assistant: "bg-primary text-primary-foreground",
  manager: "bg-primary/15 text-primary ring-1 ring-inset ring-primary/35",
  agent: "bg-accent-2/15 text-accent-2 ring-1 ring-inset ring-accent-2/40",
  chat: "text-text-3 ring-1 ring-inset ring-border",
};

/** The icon that says what a node is: an agent's own icon, a speech bubble for a chat. */
export function OrgAvatar({ node, size = "md" }: { node: Pick<OrgNode, "kind" | "icon">; size?: keyof typeof AVATAR_SIZES }) {
  const Icon = node.kind === "chat" ? MessageSquare : orgIconComponent(node.icon);
  return (
    <span
      data-org-avatar={node.kind}
      className={cn("relative inline-grid shrink-0 place-items-center", AVATAR_SIZES[size], KIND_STYLE[node.kind])}
    >
      <Icon aria-hidden className={ICON_SIZES[size]} />
      {node.kind === "agent" && <span aria-hidden className="absolute -bottom-[3px] -right-[3px] size-2.5 rounded-[4px] bg-accent-2 ring-2 ring-panel" />}
    </span>
  );
}

const DOT: Record<OrgChatState | "archived", string> = {
  working: "bg-success shadow-[0_0_0_3px_color-mix(in_srgb,var(--color-success)_18%,transparent)]",
  needs: "bg-error",
  idle: "bg-text-3/70",
  archived: "bg-transparent ring-[1.5px] ring-inset ring-text-3",
};

export const stateKey = (node: Pick<OrgNode, "state" | "archived">): OrgChatState | "archived" => (node.archived ? "archived" : node.state);

export const STATE_TEXT: Record<OrgChatState | "archived", string> = {
  working: "Working", needs: "Needs you", idle: "Idle", archived: "Archived",
};

export function StatusDot({ state }: { state: OrgChatState | "archived" }) {
  return <span data-org-dot={state} aria-hidden className={cn("inline-block size-[7px] shrink-0 rounded-full", DOT[state])} />;
}

export function StateLine({ node, className }: { node: Pick<OrgNode, "state" | "archived">; className?: string }) {
  const key = stateKey(node);
  return (
    <span className={cn("inline-flex min-w-0 items-center gap-1.5 text-[10.5px]", key === "needs" ? "font-medium text-error-ink" : "text-text-2", className)}>
      <StatusDot state={key} />
      <span className="truncate">{STATE_TEXT[key]}</span>
    </span>
  );
}

/** What a node says about its kind, beside its name. */
export const KIND_LABEL: Record<OrgNodeKind, string> = { assistant: "Assistant", manager: "Manager", agent: "Agent", chat: "Chat" };

export function KindBadge({ kind }: { kind: OrgNodeKind }) {
  if (kind === "chat") return null;
  return (
    <span className={cn(
      "inline-flex h-[17px] items-center rounded-[5px] px-[5px] text-[10px] font-semibold tracking-wide",
      kind === "agent" ? "bg-accent-2/15 text-accent-2" : "bg-primary/12 text-primary",
    )}>
      {KIND_LABEL[kind]}
    </span>
  );
}
