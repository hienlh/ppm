/**
 * The second press on a card's button that cannot be undone: the button's own words and what it
 * does, repeated where the user is looking, with "Yes, do it" and "Cancel". Nothing is sent until
 * Yes; Cancel leaves the card as it was. The server asks for the same second press (`confirmed`),
 * so a surface that skipped this would be refused rather than act.
 *
 * Y presses Yes, N or Esc presses Cancel (`use-confirm-keys.ts`; never Enter), and the caps say so.
 */
import { useRef } from "react";
import { TriangleAlert } from "@/lib/icons";
import { CANCEL_CAP_KEY, CONFIRM_KEY } from "@/lib/confirm-keys";
import { escapeHiddenCharacters } from "../../../../shared/reveal-hidden-characters";
import { IRREVERSIBLE_QUESTION_PREFIX } from "../../../../shared/assistant-cards";
import { CardButton } from "./card-shell";
import { keyCap } from "../waiting/waiting-inbox-model";
import { Kbd } from "../waiting/waiting-kbd";
import { useConfirmKeys } from "./use-confirm-keys";

export function CardConfirmPress({ label, does, disabled, onConfirm, onCancel }: {
  label: string;
  does?: string;
  disabled: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  useConfirmKeys({ boxRef: box, onConfirm: disabled ? undefined : onConfirm, onCancel: disabled ? undefined : onCancel });
  return (
    <div ref={box} tabIndex={-1} role="alertdialog" aria-label="Confirm" className="space-y-2 rounded-lg border border-error/40 bg-error/5 px-3 py-2 outline-none" data-card-confirm="">
      <p className="flex items-start gap-1.5 text-[13px] leading-snug text-text-primary">
        <TriangleAlert className="mt-0.5 size-3.5 shrink-0 text-error" />
        <span className="min-w-0 break-words">
          <span className="font-semibold">{IRREVERSIBLE_QUESTION_PREFIX}</span>{" "}
          “{escapeHiddenCharacters(label)}”{does ? `: ${escapeHiddenCharacters(does)}` : ""}
        </span>
      </p>
      <div className="flex flex-wrap gap-1.5">
        <CardButton variant="danger" disabled={disabled} onClick={onConfirm}>Yes, do it<Kbd onPrimary className="max-md:hidden">{keyCap(CONFIRM_KEY)}</Kbd></CardButton>
        <CardButton disabled={disabled} onClick={onCancel}>Cancel<Kbd className="max-md:hidden">{keyCap(CANCEL_CAP_KEY)}</Kbd></CardButton>
      </div>
    </div>
  );
}
