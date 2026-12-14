/**
 * The second press on a card's button that cannot be undone: the button's own words and what it
 * does, repeated where the user is looking, with "Yes, do it" and "Cancel". Nothing is sent until
 * Yes; Cancel leaves the card as it was. The server asks for the same second press (`confirmed`),
 * so a surface that skipped this would be refused rather than act.
 */
import { TriangleAlert } from "@/lib/icons";
import { escapeHiddenCharacters } from "../../../../shared/reveal-hidden-characters";
import { IRREVERSIBLE_QUESTION_PREFIX } from "../../../../shared/assistant-cards";
import { CardButton } from "./card-shell";

export function CardConfirmPress({ label, does, disabled, onConfirm, onCancel }: {
  label: string;
  does?: string;
  disabled: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  return (
    <div role="alertdialog" aria-label="Confirm" className="space-y-2 rounded-lg border border-error/40 bg-error/5 px-3 py-2" data-card-confirm="">
      <p className="flex items-start gap-1.5 text-[13px] leading-snug text-text-primary">
        <TriangleAlert className="mt-0.5 size-3.5 shrink-0 text-error" />
        <span className="min-w-0 break-words">
          <span className="font-semibold">{IRREVERSIBLE_QUESTION_PREFIX}</span>{" "}
          “{escapeHiddenCharacters(label)}”{does ? `: ${escapeHiddenCharacters(does)}` : ""}
        </span>
      </p>
      <div className="flex flex-wrap gap-1.5">
        <CardButton variant="danger" disabled={disabled} onClick={onConfirm}>Yes, do it</CardButton>
        <CardButton disabled={disabled} onClick={onCancel}>Cancel</CardButton>
      </div>
    </div>
  );
}
