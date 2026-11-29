/**
 * A change an AI proposed to a layer that PPM did not apply, waiting on the user: the lines it
 * removes and adds against the rules in force, with Approve and Keep rules. On a phone the same
 * change opens from a one-line strip into a bottom sheet whose buttons sit under the thumb.
 */
import { Check, TriangleAlert, Undo2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import type { OrgRulesLayerView } from "../../../shared/org-rules";
import { shortTime } from "./org-rules-layer-style";

type Held = NonNullable<OrgRulesLayerView["held"]>;

function ChangedLines({ held }: { held: Held }) {
  return (
    <div className="overflow-hidden rounded-lg border border-border-soft bg-panel" data-testid="org-rules-held-lines">
      {held.removed.map((line, i) => (
        <p key={`r${i}`} className="border-b border-border-soft bg-error/10 px-3 py-1.5 text-xs text-text-2 line-through last:border-b-0" data-diff-op="remove">− {line}</p>
      ))}
      {held.added.map((line, i) => (
        <p key={`a${i}`} className="border-b border-border-soft bg-success/10 px-3 py-1.5 text-xs last:border-b-0" data-diff-op="add">+ {line}</p>
      ))}
      {held.added.length + held.removed.length === 0 && <p className="px-3 py-1.5 text-xs text-text-3">Only spacing or order changes.</p>}
    </div>
  );
}

interface Props {
  layer: OrgRulesLayerView;
  busy: boolean;
  error: string | null;
  onDecide(layer: OrgRulesLayerView, action: "approve" | "revert"): void;
}

const title = (layer: OrgRulesLayerView, held: Held) =>
  `A change to “${layer.label}” is waiting on you${held.removed.length > 0 ? ": it removes lines" : ""}`;

function Buttons({ layer, busy, onDecide }: Pick<Props, "layer" | "busy" | "onDecide">) {
  return (
    <>
      <Button className={TEXT_BUTTON} disabled={busy} onClick={() => onDecide(layer, "approve")} data-testid="org-rules-approve"><Check className="size-3.5" />Approve</Button>
      <Button variant="outline" className={TEXT_BUTTON} disabled={busy} onClick={() => onDecide(layer, "revert")} data-testid="org-rules-keep"><Undo2 className="size-3.5" />Keep rules</Button>
    </>
  );
}

/** Desktop: the whole card inline at the top of the page. */
export function HeldChangeCard({ layer, busy, error, onDecide }: Props) {
  const held = layer.held;
  if (!held) return null;
  return (
    <div className="flex flex-col gap-2 rounded-xl border border-warning/45 bg-warning/[0.07] p-3" data-testid="org-rules-held" data-layer={layer.scope.kind}>
      <p className="flex items-center gap-2 text-[12.5px] font-semibold">
        <TriangleAlert className="size-3.5 shrink-0 text-warning-ink" />
        <span className="min-w-0">{title(layer, held)}</span>
        {layer.lastChange && <span className="ml-auto shrink-0 text-[11px] font-normal text-text-3">{shortTime(layer.lastChange.at)}</span>}
      </p>
      <p className="text-xs leading-relaxed text-text-2">
        Removing or loosening a line never applies by itself, so PPM kept the rules as they were. Nothing changes for the chats that receive this layer until you approve it.
      </p>
      <ChangedLines held={held} />
      {error && <p className="text-xs text-error-ink" role="alert">{error}</p>}
      <div className="flex gap-1.5"><Buttons layer={layer} busy={busy} onDecide={onDecide} /></div>
    </div>
  );
}

/** Phone: a strip that opens the change in a bottom sheet. */
export function HeldChangeStrip({ layer, open, onOpen, onClose, busy, error, onDecide }: Props & { open: boolean; onOpen(): void; onClose(): void }) {
  const held = layer.held;
  if (!held) return null;
  return (
    <>
      <button
        type="button" onClick={onOpen} data-testid="org-rules-held-strip"
        className={cn("flex w-full items-center gap-2 rounded-xl border border-warning/45 bg-warning/[0.07] px-3 py-2 text-left text-xs")}
      >
        <TriangleAlert className="size-3.5 shrink-0 text-warning-ink" />
        <span className="min-w-0 flex-1">A change to “{layer.label}” is waiting on you.</span>
        <span className="shrink-0 font-semibold text-primary">View</span>
      </button>
      <BottomSheet open={open} onClose={onClose}>
        <div className="flex max-h-[80dvh] flex-col gap-3 p-4" data-testid="org-rules-held-sheet">
          <p className="text-sm font-semibold">{title(layer, held)}</p>
          <div className="min-h-0 flex-1 overflow-y-auto"><ChangedLines held={held} /></div>
          <p className="text-xs text-text-3">Applies to every chat that receives this layer. It also shows on Telegram as a card with two buttons.</p>
          {error && <p className="text-xs text-error-ink" role="alert">{error}</p>}
          <div className="flex gap-1.5"><Buttons layer={layer} busy={busy} onDecide={onDecide} /></div>
        </div>
      </BottomSheet>
    </>
  );
}
