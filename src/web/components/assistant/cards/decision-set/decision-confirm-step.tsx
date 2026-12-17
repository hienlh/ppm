/**
 * The second step of a decision card in the inbox and the set: what the server asked before it would send ("This cannot be
 * undone: …", or "send anyway?" for a day-old card or one that no longer waits). Y presses the yes button, and N or Esc the cancel
 * button where there is one (`use-confirm-keys.ts`; never Enter, so a held Enter cannot go through it). Focus moves to the
 * step when it opens and back when it closes.
 */
import { useRef, type RefObject } from "react";
import { CANCEL_CAP_KEY, CONFIRM_KEY } from "@/lib/confirm-keys";
import { IRREVERSIBLE_QUESTION_PREFIX } from "../../../../../shared/assistant-cards";
import { keyCap } from "../../waiting/waiting-inbox-model";
import { Kbd } from "../../waiting/waiting-kbd";
import { useConfirmKeys } from "../use-confirm-keys";
import { SET_BUTTON, toneButtons } from "./decision-set-buttons";

export function DecisionConfirmStep({ question, tone, busy, onConfirm, onCancel, returnFocusRef }: {
  question: string;
  tone: "decision" | "urgent";
  busy: boolean;
  onConfirm: () => void;
  /** Takes the question back without sending; only a button that cannot be undone has one. */
  onCancel?: () => void;
  /** The button that opened the step, for the focus to go back to. */
  returnFocusRef?: RefObject<HTMLElement | null>;
}) {
  const box = useRef<HTMLDivElement>(null);
  const irreversible = question.startsWith(IRREVERSIBLE_QUESTION_PREFIX);
  useConfirmKeys({ boxRef: box, onConfirm: busy ? undefined : onConfirm, onCancel: busy || !irreversible || !onCancel ? undefined : onCancel, returnFocusRef });
  return (
    <div ref={box} tabIndex={-1} className="flex flex-wrap items-center gap-2 rounded-lg border border-warning/40 bg-warning/5 px-3 py-2 text-xs outline-none" role="alert" data-decision-confirm="">
      <span className="min-w-0 flex-1">{question}</span>
      <button type="button" className={toneButtons(tone).primary} onClick={onConfirm} disabled={busy}>
        {irreversible ? "Yes, do it" : "Send anyway"}<Kbd className="max-md:hidden">{keyCap(CONFIRM_KEY)}</Kbd>
      </button>
      {irreversible && onCancel && (
        <button type="button" className={SET_BUTTON.plain} onClick={onCancel} disabled={busy}>Cancel<Kbd className="max-md:hidden">{keyCap(CANCEL_CAP_KEY)}</Kbd></button>
      )}
    </div>
  );
}