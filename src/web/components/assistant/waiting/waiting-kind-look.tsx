import type { ComponentType } from "react";
import { BellRing, CircleCheckIcon, CircleHelp, GitMerge, MessageSquare, Settings2, ShieldCheck, TriangleAlert, XCircle } from "@/lib/icons";
import { cn } from "@/lib/utils";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { hasReplyRequest } from "@/stores/assistant-open-cards-store";

export type KindTone = "accent" | "warning" | "error" | "success" | "info" | "violet" | "neutral";
export interface KindLook { label: string; Icon: ComponentType<{ className?: string }>; tone: KindTone }

/** What a card is, in the words and colour the inbox gives its row and its detail. */
export function kindLook(card: AssistantCard): KindLook {
  const replies = card.replyRequests?.filter(r => r.state !== "closed");
  if (card.status !== "open" && hasReplyRequest(card) && replies?.length) {
    return { label: replies.some(r => r.unread) ? "New result" : replies.every(r => r.state === "result") ? "Result" : "Waiting for result", Icon: MessageSquare, tone: "accent" };
  }
  switch (card.kind) {
    case "urgent": return { label: "Urgent decision", Icon: TriangleAlert, tone: "error" };
    case "needs_decision": return { label: "Decision", Icon: GitMerge, tone: "warning" };
    case "approval": return { label: "Approval", Icon: ShieldCheck, tone: "accent" };
    case "question": return { label: "Question", Icon: CircleHelp, tone: "info" };
    case "rules_change": return { label: "Rules change", Icon: Settings2, tone: "violet" };
    case "done": return { label: "Done", Icon: CircleCheckIcon, tone: "success" };
    case "failed": return { label: "Failed", Icon: XCircle, tone: "error" };
    case "budget": return { label: "Messaging paused", Icon: BellRing, tone: "warning" };
    default: return { label: card.kind.replaceAll("_", " "), Icon: BellRing, tone: "neutral" };
  }
}

/** The tinted square behind an icon (the colour says the kind; the label always says it too). */
export const TONE_TILE: Record<KindTone, string> = {
  accent: "bg-accent-wash text-primary",
  warning: "bg-warning/15 text-warning-ink",
  error: "bg-error/15 text-error-ink",
  success: "bg-success/15 text-success",
  info: "bg-info/15 text-info",
  violet: "bg-accent-2/15 text-accent-2",
  neutral: "bg-surface-hover text-text-2",
};

export function KindTile({ look, className }: { look: KindLook; className?: string }) {
  return <span aria-hidden="true" className={cn("grid size-7 shrink-0 place-items-center rounded-lg [&_svg]:size-[15px]", TONE_TILE[look.tone], className)}><look.Icon /></span>;
}
