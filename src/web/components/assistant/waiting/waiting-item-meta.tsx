import { BellRing, Check, FileText, MessageSquare, ShieldCheck, TriangleAlert, XCircle } from "@/lib/icons";
import type { AssistantCard } from "../../../../shared/assistant-cards";

/** Semantic labels keep priority understandable without relying on colour. */
export function waitingAppearance(kind: AssistantCard["kind"]) {
  switch (kind) {
    case "urgent": return { label: "Urgent decision", Icon: TriangleAlert, tone: "text-error-ink" };
    case "needs_decision": return { label: "Needs decision", Icon: BellRing, tone: "text-warning-ink" };
    case "approval": return { label: "Tool approval", Icon: ShieldCheck, tone: "text-primary" };
    case "question": return { label: "Chat question", Icon: MessageSquare, tone: "text-primary" };
    case "rules_change": return { label: "Rules change", Icon: FileText, tone: "text-text-secondary" };
    case "done": return { label: "Unread · Done", Icon: Check, tone: "text-text-secondary" };
    case "failed": return { label: "Unread · Failed", Icon: XCircle, tone: "text-text-secondary" };
    default: return { label: kind.replaceAll("_", " "), Icon: FileText, tone: "text-text-secondary" };
  }
}

export function waitingAge(createdAt: number, now = Date.now()): string {
  const minutes = Math.max(0, Math.floor((now - createdAt) / 60_000));
  return minutes < 60 ? `waiting ${minutes}m` : minutes < 1440 ? `waiting ${Math.floor(minutes / 60)}h` : `waiting ${Math.floor(minutes / 1440)}d`;
}

export function WaitingItemMeta({ card }: { card: AssistantCard }) {
  const active = card.replyRequests?.filter(r => r.state !== "closed");
  const { label, Icon, tone } = active?.length ? { label: active.some(r => r.unread) ? "New result or update" : active.every(r => r.state === "result") ? "Result returned" : "Waiting for result", Icon: MessageSquare, tone: "text-primary" } : waitingAppearance(card.kind);
  return <span className="mt-0.5 flex items-center gap-2 text-[11px] leading-4 text-text-secondary">
    <span className={`inline-flex shrink-0 items-center gap-1 ${tone}`}><Icon className="size-3" />{label}</span>
    <span className="min-w-0 truncate">{card.projectName ?? "PPM"}</span>
    <span className="ml-auto shrink-0">{waitingAge(card.createdAt)}</span>
  </span>;
}
