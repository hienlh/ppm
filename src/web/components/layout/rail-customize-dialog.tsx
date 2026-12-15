import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { useSettingsStore } from "@/stores/settings-store";
import { placementOf, type RailPlacement } from "@/lib/rail/rail-model";
import { cn } from "@/lib/utils";
import type { RailItem } from "./rail-item";

const PLACES: { value: RailPlacement; label: string }[] = [
  { value: "rail", label: "Rail" },
  { value: "more", label: "More" },
  { value: "hidden", label: "Hidden" },
];

/** Every rail item with where it goes: on the rail, in More, or hidden. The only place a hidden item shows. */
export function RailCustomizeDialog({ items, onClose }: { items: RailItem[]; onClose: () => void }) {
  const placements = useSettingsStore((s) => s.railPlacements);
  const setRailPlacement = useSettingsStore((s) => s.setRailPlacement);
  const resetRailPlacements = useSettingsStore((s) => s.resetRailPlacements);
  const railClassic = useSettingsStore((s) => s.railClassic);
  const setRailClassic = useSettingsStore((s) => s.setRailClassic);

  const group = (title: string, list: RailItem[]) => (
    <div className="space-y-1">
      <div className="text-[11px] font-semibold uppercase tracking-wide text-text-subtle">{title}</div>
      {list.map((item) => {
        const Icon = item.icon;
        const at = placementOf(item.id, placements);
        return (
          <div key={item.id} data-customize-item={item.id} className="flex items-center gap-2.5 py-0.5">
            <Icon className="size-4 shrink-0 text-text-subtle" />
            <span className="min-w-0 flex-1 truncate text-sm">{item.label.split(" · ")[0]}</span>
            <div role="radiogroup" aria-label={`${item.label.split(" · ")[0]} placement`} className="flex rounded-md border border-border p-0.5">
              {PLACES.map((p) => (
                <button
                  key={p.value}
                  type="button"
                  role="radio"
                  aria-checked={at === p.value}
                  data-place={p.value}
                  onClick={() => setRailPlacement(item.id, p.value)}
                  className={cn(
                    "rounded px-2 py-0.5 text-xs",
                    at === p.value ? "bg-accent-wash text-primary font-medium" : "text-text-subtle hover:text-foreground",
                  )}
                >
                  {p.label}
                </button>
              ))}
            </div>
          </div>
        );
      })}
    </div>
  );

  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent className="max-w-md">
        <DialogHeader>
          <DialogTitle>Customize rail</DialogTitle>
          <DialogDescription>
            Pinned items stay one click away. The rest wait in More; hidden ones show only here. Notifications and Settings always stay.
          </DialogDescription>
          <p data-customize-hidden-note="" className="text-xs text-text-subtle">
            A hidden item&apos;s alerts (counts, red dots) are not shown on the rail or on More.
          </p>
        </DialogHeader>
        <div className="max-h-[60vh] space-y-4 overflow-y-auto pr-1">
          {group("Panels", items.filter((i) => i.group === "panel"))}
          {group("Windows", items.filter((i) => i.group === "window"))}
        </div>
        <div className="flex items-center justify-between gap-4 border-t border-border pt-3">
          <div>
            <p className="text-sm font-medium">Classic rail</p>
            <p className="text-xs text-text-subtle">Show every item on the rail, as before.</p>
          </div>
          <Switch aria-label="Classic rail" checked={railClassic} onCheckedChange={setRailClassic} />
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={resetRailPlacements}>Reset to default</Button>
          <Button onClick={onClose}>Done</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
