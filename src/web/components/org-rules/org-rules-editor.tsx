/**
 * The editor for one layer: the user types the rules, sees which lines the save adds and removes
 * against the rules in force, how big the layer is against its limit, and who will receive the
 * change. Saving is approving: it applies at once, with no card, and the chats read it at their
 * next turn without restarting. Starts from the rules in force whole, so a line an AI added and
 * the user keeps becomes approved by saving.
 */
import { useEffect, useRef, useState } from "react";
import { Check, Info } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { orgRulesLayerMaxBytes, type OrgRulesLayerDetail } from "../../../shared/org-rules";
import { LAYER_SWATCH } from "./org-rules-layer-style";
import { editedLines, kilobytes } from "./org-rules-lines";

const bytesOf = (text: string): number => new TextEncoder().encode(text).length;

interface Props {
  detail: OrgRulesLayerDetail;
  busy: boolean;
  error: string | null;
  onSave(text: string): void;
  onCancel(): void;
}

function receiversLine(r: OrgRulesLayerDetail["receivers"]): string {
  const agents = `${r.agents} agent${r.agents === 1 ? "" : "s"}`;
  const children = `${r.childChats} child chat${r.childChats === 1 ? "" : "s"}`;
  return r.agents + r.childChats === 0 ? "No chat receives this layer yet." : `${agents} and ${children} receive this layer.`;
}

export function LayerEditor({ detail, busy, error, onSave, onCancel }: Props) {
  const { layer, receivers } = detail;
  const [text, setText] = useState(layer.accepted);
  const area = useRef<HTMLTextAreaElement>(null);
  // Starts again when the layer being edited is another one, never on a refresh of the same one.
  const editedScope = `${layer.scope.kind}/${layer.scope.id}`;
  useEffect(() => { setText(layer.accepted); area.current?.focus(); }, [editedScope]); // eslint-disable-line react-hooks/exhaustive-deps

  const bytes = bytesOf(text);
  // Text already past the limit may be shortened step by step; only a save that grows it is refused.
  const max = layer.maxBytes ?? orgRulesLayerMaxBytes(layer.scope.kind);
  const over = bytes > max && bytes > bytesOf(layer.accepted);
  const { added, removed } = editedLines(layer.accepted, text);
  const unchanged = text === layer.accepted;

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3" data-testid="org-rules-editor" data-layer={layer.scope.kind}>
      <div className="flex items-center gap-2">
        <span className="h-4 w-[3px] rounded-sm" style={{ backgroundColor: LAYER_SWATCH[layer.scope.kind] }} />
        <b className="text-sm">Edit {layer.label}</b>
        <span className="ml-auto truncate text-[11px] text-text-3">{layer.who}</span>
      </div>
      <textarea
        ref={area} value={text} onChange={(e) => setText(e.target.value)} spellCheck={false} aria-label={`Rules of ${layer.label}`}
        className="min-h-40 w-full flex-1 resize-none rounded-lg border border-border bg-panel-2 p-3 font-mono text-xs leading-relaxed outline-none focus-visible:border-primary max-md:text-[13px]"
        data-testid="org-rules-textarea"
      />
      <p className={cn("text-[11px]", over ? "text-error-ink" : "text-text-3")} data-testid="org-rules-size">
        {kilobytes(bytes)} of {kilobytes(max)}{over ? ": too long, shorten it to save" : ""}
      </p>
      {(added.length > 0 || removed.length > 0) && (
        <div className="max-h-40 overflow-y-auto rounded-lg border border-border-soft" data-testid="org-rules-diff">
          <p className="bg-surface-hover px-3 py-1 text-[11px] font-semibold text-text-2">Changes against the rules in force</p>
          {removed.map((l, i) => <p key={`r${i}`} className="border-t border-border-soft bg-error/10 px-3 py-1 text-xs text-text-2 line-through">− {l}</p>)}
          {added.map((l, i) => <p key={`a${i}`} className="border-t border-border-soft bg-success/10 px-3 py-1 text-xs">+ {l}</p>)}
        </div>
      )}
      <p className="flex items-start gap-2 rounded-lg border border-border-soft bg-panel-2 p-2.5 text-xs leading-relaxed text-text-2">
        <Info className="mt-0.5 size-3.5 shrink-0" />
        <span>
          Saving applies at once, without a card. {receiversLine(receivers)} Each reads the new version at its next turn; nothing restarts.
          {layer.scope.kind === "project" && " The project's rules file is kept in step."}
        </span>
      </p>
      {error && <p className="text-xs text-error-ink" role="alert" data-testid="org-rules-error">{error}</p>}
      <div className="flex justify-end gap-1.5">
        <Button variant="outline" className={TEXT_BUTTON} onClick={onCancel} disabled={busy}>Cancel</Button>
        <Button className={TEXT_BUTTON} disabled={busy || over || unchanged} onClick={() => onSave(text)} data-testid="org-rules-save">
          <Check className="size-3.5" />Save
        </Button>
      </div>
    </div>
  );
}
