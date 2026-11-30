/**
 * How a layer is picked on the Rules screen: a card per layer in the rail when the page is wide, a
 * row of filter chips when it is narrow. Both show the layer's line count and whether a change
 * waits on the user; picking one focuses it (history, editor) or filters the merged view to it.
 */
import { Lock, Pencil } from "@/lib/icons";
import { cn } from "@/lib/utils";
import type { OrgRuleScope, OrgRulesLayerView } from "../../../shared/org-rules";
import { LAYER_SWATCH } from "./org-rules-layer-style";

export const sameScope = (a: OrgRuleScope, b: OrgRuleScope | null): boolean => !!b && a.kind === b.kind && a.id === b.id;

export function LayerCard({ layer, on, onPick }: { layer: OrgRulesLayerView; on: boolean; onPick(scope: OrgRuleScope): void }) {
  return (
    <button
      type="button" onClick={() => onPick(layer.scope)} aria-pressed={on} data-testid="org-rules-layer-card" data-layer={layer.scope.kind}
      className={cn(
        "relative flex w-full flex-col gap-0.5 rounded-xl border bg-panel-2 py-2 pr-2.5 pl-3.5 text-left",
        on ? "border-primary shadow-[0_0_0_3px_var(--accent-wash)]" : "border-border",
      )}
    >
      <span className="absolute inset-y-2 left-0 w-[3px] rounded-r-sm" style={{ backgroundColor: LAYER_SWATCH[layer.scope.kind] }} />
      <span className="flex items-center gap-1.5 text-[12.5px] font-semibold">
        <span className="min-w-0 truncate">{layer.label}</span>
        <span className="ml-auto shrink-0 text-[11px] font-medium text-text-3">{layer.lines} line{layer.lines === 1 ? "" : "s"}</span>
      </span>
      <span className="truncate text-[11px] text-text-3">{layer.who}</span>
      <span className="mt-0.5 flex items-start gap-1.5 text-[11px] text-text-3">
        {layer.scope.kind === "global" ? <Lock className="mt-0.5 size-3 shrink-0" /> : <Pencil className="mt-0.5 size-3 shrink-0" />}
        <span className="min-w-0">{layer.edit}</span>
      </span>
      {layer.held && <span className="mt-0.5 w-fit rounded bg-warning/15 px-1.5 py-px text-[10px] font-semibold text-warning-ink">1 change waits</span>}
    </button>
  );
}

export function LayerChips({ layers, only, onOnly, total, hideAll = false }: {
  layers: OrgRulesLayerView[]; only: OrgRuleScope | null; onOnly(scope: OrgRuleScope | null): void; total: number;
  /** No "All" chip: for a page that always shows exactly one layer. */
  hideAll?: boolean;
}) {
  const chip = "inline-flex h-[26px] shrink-0 items-center gap-1.5 rounded-full border px-2 text-[11.5px]";
  return (
    <div className="flex gap-1.5 overflow-x-auto" role="group" aria-label="Show a layer" data-testid="org-rules-chips">
      {!hideAll && (
        <button type="button" onClick={() => onOnly(null)} aria-pressed={only === null}
          className={cn(chip, only === null ? "border-primary bg-accent-wash text-text" : "border-border text-text-2")}>
          All <span className="text-text-3">{total}</span>
        </button>
      )}
      {layers.map((layer) => (
        <button
          key={`${layer.scope.kind}/${layer.scope.id}`} type="button" onClick={() => onOnly(layer.scope)} aria-pressed={sameScope(layer.scope, only)}
          className={cn(chip, sameScope(layer.scope, only) ? "border-primary bg-accent-wash text-text" : "border-border text-text-2")}
        >
          <span className="h-3 w-[3px] rounded-sm" style={{ backgroundColor: LAYER_SWATCH[layer.scope.kind] }} />
          <span className="max-w-28 truncate">{layer.label}</span>
          <span className="text-text-3">{layer.lines}</span>
        </button>
      ))}
    </div>
  );
}
