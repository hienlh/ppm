import { cn } from "@/lib/utils";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { escapeHiddenCharacters } from "../../../../shared/reveal-hidden-characters";
import { cardTime } from "../cards/card-shell";
import { kindLook, TONE_PILL } from "./waiting-kind-look";
import { waitedLabel } from "./waiting-inbox-model";

/** Who the request is from, as one line. */
export function fromLine(card: AssistantCard): string {
  const when = cardTime(card.createdAt);
  if (card.payload.chat) return `From chat “${escapeHiddenCharacters(card.payload.chat.title)}” in ${card.projectName ?? "PPM"} · ${when}`;
  return card.projectName ? `From the ${card.projectName} manager · ${when}` : `From PPM · ${when}`;
}

/**
 * The top of an open request: what it is (a pill), the project, how long it has waited, the 18px
 * title and who it is from. The cards put this at the head of their own scrolling body, so the
 * title is written once, here, and not again inside the card.
 */
export function WaitingDetailHead({ card, now = Date.now() }: { card: AssistantCard; now?: number }) {
  const look = kindLook(card);
  return (
    <header className="space-y-1" data-waiting-head="">
      <div className="flex flex-wrap items-center gap-1.5">
        <span className={cn("inline-flex h-[22px] items-center gap-1.5 rounded-full px-2 text-[11.5px] font-semibold [&_svg]:size-[13px]", TONE_PILL[look.tone])} data-card-kind-label=""><look.Icon />{look.label}</span>
        {card.projectName && <span className="inline-flex h-[22px] max-w-full items-center truncate rounded-full border border-border-soft px-2 text-[11.5px] font-medium text-text-secondary">{card.projectName}</span>}
        <span className="ml-auto text-[11.5px] text-text-secondary @max-[40rem]/win:ml-0 @max-[40rem]/win:w-full" data-waiting-waited="">{waitedLabel(card, now)}</span>
      </div>
      <h2 className="break-words pt-2 text-lg font-semibold leading-[26px] tracking-[-0.01em] text-text [text-wrap:balance]" data-card-title="">{card.title}</h2>
      <p className="text-xs text-text-secondary" data-waiting-from="">{fromLine(card)}</p>
      {/* The server's own words about whose text this is (a manager AI's, or PPM's): never dropped. */}
      {card.provenance && <p className="text-[11px] italic text-text-secondary" data-card-provenance="">{card.provenance}</p>}
    </header>
  );
}
