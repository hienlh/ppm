/**
 * The palette's "Open Org Chart" entry, listed only while the agent team feature is on. Published
 * to the command registry, which is how the keyboard and the PPM Assistant see the entry the
 * palette does.
 */
import { useEffect, useMemo } from "react";
import { Users } from "@/lib/icons";
import { publishCommandSource, type AppCommand } from "@/lib/commands/command-registry";
import { useOrgEnabled } from "@/stores/org-store";
import { openOrgChart } from "./open-org-chart";

export function useOrgPaletteCommands(): AppCommand[] {
  const enabled = useOrgEnabled();
  const commands = useMemo<AppCommand[]>(() => (enabled ? [{
    id: "org-chart", label: "Open Org Chart", icon: Users, changesData: false,
    keywords: "org chart agents team hierarchy reports superior department manager roles",
    run: () => openOrgChart(),
  }] : []), [enabled]);
  useEffect(() => publishCommandSource("org", commands), [commands]);
  return commands;
}
