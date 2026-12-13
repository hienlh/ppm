/**
 * The palette's agent chart entries, listed only while the agent team feature is on: "Open Org
 * Chart" and the three layout choices. Published to the command registry, which is how the
 * keyboard and the PPM Assistant (`ui_run_command`) see the entries the palette does.
 */
import { useEffect, useMemo } from "react";
import { Columns3, IndentIncrease, LayoutGrid, Users } from "@/lib/icons";
import { publishCommandSource, type AppCommand } from "@/lib/commands/command-registry";
import { useOrgEnabled } from "@/stores/org-store";
import { useOrgLayoutStore } from "@/stores/org-layout-store";
import type { OrgLayoutPref } from "@/lib/org/org-layout";
import { openOrgChart } from "./open-org-chart";

const LAYOUTS: Array<{ pref: OrgLayoutPref; label: string; icon: AppCommand["icon"]; keywords: string }> = [
  { pref: "vertical", label: "Org Chart: Vertical Layout", icon: IndentIncrease, keywords: "org chart layout vertical tree indented list top down" },
  { pref: "horizontal", label: "Org Chart: Horizontal Layout", icon: Columns3, keywords: "org chart layout horizontal side by side wide levels" },
  { pref: "auto", label: "Org Chart: Automatic Layout", icon: LayoutGrid, keywords: "org chart layout automatic auto crowded default" },
];

export function useOrgPaletteCommands(): AppCommand[] {
  const enabled = useOrgEnabled();
  const pref = useOrgLayoutStore((s) => s.pref);
  const commands = useMemo<AppCommand[]>(() => (enabled ? [
    {
      id: "org-chart", label: "Open Org Chart", icon: Users, changesData: false,
      keywords: "org chart agents team hierarchy reports superior department manager roles",
      run: () => openOrgChart(),
    },
    // The one already chosen is left out, so the list offers only what would change something.
    ...LAYOUTS.filter((l) => l.pref !== pref).map((l): AppCommand => ({
      id: `org-chart-layout-${l.pref}`, label: l.label, icon: l.icon, changesData: false, keywords: l.keywords,
      run: () => useOrgLayoutStore.getState().setPref(l.pref),
    })),
  ] : []), [enabled, pref]);
  useEffect(() => publishCommandSource("org", commands), [commands]);
  return commands;
}
