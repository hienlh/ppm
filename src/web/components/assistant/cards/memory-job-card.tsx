/** The daily memory job's card (ppm-rs only): one a day. Each entry is reviewed in Settings → Memory. */
import { Lightbulb, Save, X } from "@/lib/icons";
import { actOnAllProposals } from "@/lib/api-memory-job";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { CardButton, CardShell } from "./card-shell";
import { useCardAction } from "./use-card-action";

export function MemoryJobCard({ card, onCard }: { card: AssistantCard; onCard?: (card: AssistantCard) => void }) {
  const { busy, error, run } = useCardAction(onCard);
  const open = card.status === "open";
  const all = (action: "save" | "dismiss") => void run(async () => { await actOnAllProposals(action); return {}; });
  return (
    <CardShell
      card={card}
      look={{ label: "Memory", Icon: Lightbulb, tone: open ? "need" : "info" }}
      error={error}
      actions={open ? (
        <>
          <CardButton variant="primary" disabled={busy} onClick={() => all("save")}><Save className="size-3.5" />Save all</CardButton>
          <CardButton disabled={busy} onClick={() => all("dismiss")}><X className="size-3.5" />Dismiss all</CardButton>
        </>
      ) : undefined}
    >
      <h4 className="text-[15px] font-semibold leading-snug text-text-primary" data-card-title="">{card.title}</h4>
      <p className="whitespace-pre-line text-sm leading-relaxed text-text-secondary">{card.body}</p>
    </CardShell>
  );
}
