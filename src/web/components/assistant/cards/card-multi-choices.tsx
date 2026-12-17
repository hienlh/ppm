/**
 * The choices of a multi-select decision card (`payload.multiple`): each is a tile that ticks on and off, and one
 * Send button shows how many are ticked and sends them together. Nothing is sent by a tile. The button is on only while
 * the count fits the card's limits; a set holding a choice that cannot be undone asks once before it goes, repeating
 * what each such choice does. Once the card no longer waits the choices stay listed, every one that was sent marked.
 */
import { useState } from "react";
import { Check, TriangleAlert } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { escapeHiddenCharacters } from "../../../../shared/reveal-hidden-characters";
import { multiSelectHint, type CardOption } from "../../../../shared/assistant-cards";
import { CardConfirmPress } from "./card-confirm-press";

export function CardMultiChoices({ options, limits, pressable, sentIds, disabled, onSend }: {
  options: readonly CardOption[];
  limits: { min: number; max: number };
  /** The card waits and its whole decision is shown. */
  pressable: boolean;
  /** The options the card was answered with, if it was. */
  sentIds?: readonly string[];
  disabled: boolean;
  /** `confirmed`: the user confirmed a set that holds a choice that cannot be undone. */
  onSend: (optionIds: string[], confirmed: boolean) => void;
}) {
  const [ticked, setTicked] = useState<string[]>([]);
  const [confirming, setConfirming] = useState(false);
  const inOrder = options.filter((o) => ticked.includes(o.id));
  const risky = inOrder.filter((o) => o.irreversible);
  const ready = inOrder.length >= limits.min && inOrder.length <= limits.max;
  const toggle = (id: string) => { setConfirming(false); setTicked((t) => (t.includes(id) ? t.filter((x) => x !== id) : [...t, id])); };
  const send = () => {
    if (!ready) return;
    // A set with a choice that cannot be undone is only sent by "Yes, do it" under the question, never by Send itself.
    if (risky.length) { setConfirming(true); return; }
    onSend(inOrder.map((o) => o.id), false);
  };
  return (
    <div className="space-y-1.5" data-card-choices="" data-multi-choices="">
      <p className="text-[11px] font-medium uppercase tracking-wide text-text-subtle">{pressable ? multiSelectHint(limits, options.length) : "Choices"}</p>
      <div role="group" aria-label="Choices" className="flex flex-col gap-1.5">
        {options.map((o) => {
          const on = pressable ? ticked.includes(o.id) : !!sentIds?.includes(o.id);
          return (
            <button key={o.id} type="button" disabled={!pressable || disabled} onClick={() => toggle(o.id)} aria-pressed={on}
              data-card-choice={o.id} data-ticked={on ? "" : undefined} data-irreversible={o.irreversible ? "" : undefined}
              className={cn(
                "flex min-h-7 w-full items-start gap-2.5 rounded-lg border px-3 py-1.5 text-left transition-colors disabled:cursor-default max-md:min-h-[26px]",
                on ? "border-primary bg-accent-wash" : o.irreversible ? "border-error/50 bg-error/5 can-hover:enabled:hover:bg-error/10" : "border-border bg-surface can-hover:enabled:hover:border-accent-wash-border can-hover:enabled:hover:bg-panel-2",
                !pressable && !on && "opacity-80",
              )}>
              <span aria-hidden className={cn("mt-px grid size-[18px] shrink-0 place-items-center rounded-[5px] border", on ? "border-primary bg-primary text-primary-foreground" : "border-border bg-panel")}>{on && <Check className="size-3" />}</span>
              <span className="min-w-0 flex-1">
                <span className="block break-words text-sm font-medium leading-snug text-text-primary">{escapeHiddenCharacters(o.label)}</span>
                {o.description && <span className="mt-0.5 block break-words text-[13px] leading-relaxed text-text-secondary">{escapeHiddenCharacters(o.description)}</span>}
                {o.irreversible && <span className="mt-0.5 flex items-center gap-1 text-[11.5px] font-medium text-error-ink"><TriangleAlert className="size-3" />Cannot be undone: asks again</span>}
              </span>
            </button>
          );
        })}
      </div>
      {pressable && (
        <div className="flex">
          <button type="button" disabled={disabled || !ready} onClick={send} data-multi-send="" data-ticked-count={inOrder.length}
            className={cn(TEXT_BUTTON, "inline-flex items-center bg-primary font-medium text-primary-foreground shadow-sm disabled:opacity-50")}>Send ({inOrder.length})</button>
        </div>
      )}
      {confirming && pressable && risky.length > 0 && (
        <CardConfirmPress
          label={risky.map((o) => o.label).join(", ")}
          does={risky.map((o) => o.description).filter(Boolean).join(" ") || undefined}
          disabled={disabled}
          onConfirm={() => { setConfirming(false); onSend(inOrder.map((o) => o.id), true); }}
          onCancel={() => setConfirming(false)}
        />
      )}
    </div>
  );
}
