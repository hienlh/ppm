/**
 * A small chip under a report card's head saying where PPM handed it: to the Assistant, to a
 * project's manager chat, or that it could not. Nothing for a card that says nothing about it.
 */
import { handedToLabel } from "@/lib/card-handed-to";
import { cn } from "@/lib/utils";
import { useAssistantDisplayName } from "@/stores/assistant-name-store";
import type { AssistantCard } from "../../../../shared/assistant-cards";

export function CardHandedToChip({ card, className }: { card: AssistantCard; className?: string }) {
  // The Assistant's name, else the plain word, as the rest of its cards say it.
  const name = useAssistantDisplayName(false);
  const label = handedToLabel(card.payload, name === "PPM Assistant" ? "the Assistant" : name);
  if (!label) return null;
  const failed = label.startsWith("Not handed");
  return (
    <p className={cn("text-[11px]", className)} data-card-handed-to={failed ? "not_handed" : "handed"}>
      <span className={cn("inline-block max-w-full truncate rounded-full border px-2 py-0.5 align-top", failed ? "border-warning/40 text-warning" : "border-border text-text-subtle")}>{label}</span>
    </p>
  );
}
