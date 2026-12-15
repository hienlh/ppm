/**
 * The retire card (ppm/154 phase C, ppm-rs only): PPM measured a lesson in force as probably
 * hurting, or never used in 40 runs. The person decides: Remove (through the same undo path as
 * Learning's Remove), Keep, or Lock (kept, and never asked about again). Nothing is removed
 * without this press.
 */
import { Check, Gauge, Lock, Trash2 } from "@/lib/icons";
import { keepLesson, lockLesson, retireLesson } from "@/lib/learn-api";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { LESSON_TARGET_LABEL } from "../../../../shared/learn-items";
import { CardButton, CardShell } from "./card-shell";
import { useCardAction } from "./use-card-action";

type Props = { card: AssistantCard; onCard?: (card: AssistantCard) => void };

export function RetireCard({ card, onCard }: Props) {
  const retire = card.payload.retire;
  const itemId = card.payload.learnItem;
  const { busy, error, run } = useCardAction(onCard);
  if (!retire || !itemId) return null;
  const open = card.status === "open";
  return (
    <CardShell
      card={card}
      look={{ label: "Lesson check", Icon: Gauge, tone: "need" }}
      error={error}
      actions={open ? (
        <>
          <CardButton variant="primary" disabled={busy} onClick={() => void run(() => retireLesson(itemId))}>
            <Trash2 className="size-3.5" />Remove
          </CardButton>
          <CardButton disabled={busy} onClick={() => void run(() => keepLesson(itemId))}>
            <Check className="size-3.5" />Keep
          </CardButton>
        </>
      ) : undefined}
      secondary={open ? (
        <CardButton variant="ghost" secondary disabled={busy} onClick={() => void run(() => lockLesson(itemId, true))}>
          <Lock className="size-3.5" />Lock
        </CardButton>
      ) : undefined}
    >
      <h4 className="text-[15px] font-semibold leading-snug text-text-primary" data-card-title="">{card.title}</h4>
      <p className="text-sm leading-relaxed text-text-primary" data-retire-lesson="">“{retire.lesson}”</p>
      <p className="text-xs text-text-secondary" data-effect-line="">{retire.line}</p>
      <p className="text-xs text-text-subtle">
        Kept in {LESSON_TARGET_LABEL[retire.target].toLowerCase()}. Remove takes it out the way Learning → Remove does; Lock keeps it and stops these checks.
      </p>
    </CardShell>
  );
}
