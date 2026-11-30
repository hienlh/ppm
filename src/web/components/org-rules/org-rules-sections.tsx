/**
 * The merged rules as the chat reads them: one section per layer, outermost first, every line of
 * it with the colour bar of the layer it came from. Lines an AI added that PPM let through carry a
 * badge until the user approves them. Numbering runs across layers, so "line 7" means one line.
 */
import { Lock, Pencil } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import type { OrgRuleScope, OrgRulesLayerView } from "../../../shared/org-rules";
import { sameScope } from "./org-rules-layer-nav";
import { LAYER_SWATCH } from "./org-rules-layer-style";

interface Row {
  text: string;
  /** A Markdown heading of the layer's text: shown, but not a numbered rule. */
  heading: boolean;
  added: boolean;
}

/** The lines of a layer in the order the chat reads them: approved text, then lines an AI added. */
export function layerRows(layer: OrgRulesLayerView): Row[] {
  const rows: Row[] = [];
  for (const line of layer.approved.split(/\r?\n/)) {
    if (line.trim() === "") continue;
    rows.push({ text: line.trim(), heading: /^#{1,6}(\s|$)/.test(line.trim()), added: false });
  }
  for (const line of layer.added) rows.push({ text: line.trim(), heading: false, added: true });
  return rows;
}

interface SectionProps {
  layer: OrgRulesLayerView;
  /** Number of the first rule line of this section. */
  firstNo: number;
  selected: boolean;
  onEdit(scope: OrgRuleScope): void;
}

function LayerSection({ layer, firstNo, selected, onEdit }: SectionProps) {
  const rows = layerRows(layer);
  let no = firstNo;
  return (
    <section
      className={cn("overflow-hidden rounded-xl border bg-panel", selected ? "border-primary" : "border-border-soft")}
      data-testid="org-rules-section" data-layer={layer.scope.kind} data-layer-id={layer.scope.id}
    >
      <header className="flex min-h-8 items-center gap-2 bg-surface-hover px-2.5 py-1 text-xs font-semibold">
        <span className="h-3.5 w-[3px] shrink-0 rounded-sm" style={{ backgroundColor: LAYER_SWATCH[layer.scope.kind] }} />
        <span className="truncate">{layer.label}</span>
        <span className="min-w-0 truncate font-normal text-text-3">{layer.who}</span>
        <span className="ml-auto flex shrink-0 items-center gap-1.5">
          {layer.scope.kind === "global" && <span className="inline-flex items-center gap-1 font-normal text-text-3"><Lock className="size-3" />only you</span>}
          {layer.held && <span className="rounded bg-warning/15 px-1.5 py-0.5 text-[10px] font-semibold text-warning-ink">1 waiting</span>}
          <Button variant="ghost" className={cn(TEXT_BUTTON, "text-text-2")} onClick={() => onEdit(layer.scope)} aria-label={`Edit ${layer.label}`}>
            <Pencil className="size-3.5" />Edit
          </Button>
        </span>
      </header>
      {rows.length === 0 && <p className="border-t border-border-soft px-3 py-2 text-xs text-text-3">No rules in this layer.</p>}
      {rows.map((row, i) => row.heading ? (
        <p key={i} className="border-t border-border-soft px-3 py-1.5 text-xs font-semibold text-text-2">{row.text.replace(/^#+\s*/, "")}</p>
      ) : (
        <div
          key={i} data-testid="org-rules-line" data-added={row.added || undefined}
          className="relative flex items-start gap-2.5 border-t border-border-soft py-1.5 pr-2.5 pl-3 text-xs leading-relaxed"
        >
          <span className="absolute inset-y-0 left-0 w-[3px]" style={{ backgroundColor: LAYER_SWATCH[layer.scope.kind] }} />
          <span className="w-5 shrink-0 pt-px font-mono text-[10.5px] text-text-3">{no++}</span>
          <span className="min-w-0 flex-1 break-words">
            {row.text}
            {row.added && <span className="ml-2 rounded bg-warning/15 px-1.5 py-px text-[10px] text-warning-ink">AI added · not approved</span>}
          </span>
        </div>
      ))}
    </section>
  );
}

export function MergedSections({ layers, only, selected, onEdit }: {
  layers: OrgRulesLayerView[];
  /** Show just this layer (the phone's chip filter). */
  only: OrgRuleScope | null;
  selected: OrgRuleScope | null;
  onEdit(scope: OrgRuleScope): void;
}) {
  let next = 1;
  return (
    <div className="flex flex-col gap-2.5">
      {layers.map((layer) => {
        const firstNo = next;
        next += layerRows(layer).filter((r) => !r.heading).length;
        if (only && !sameScope(layer.scope, only)) return null;
        return <LayerSection key={`${layer.scope.kind}/${layer.scope.id}`} layer={layer} firstNo={firstNo} selected={sameScope(layer.scope, selected)} onEdit={onEdit} />;
      })}
    </div>
  );
}
