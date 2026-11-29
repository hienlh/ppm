/**
 * The `org-rules` tab: the Rules screen in the grid, in its floating window, or as the phone's tab.
 * What it shows comes from the tab's metadata (see `open-org-rules.ts`); opening it again with
 * something else changes the metadata and the screen follows.
 */
import { useMemo } from "react";
import { OrgRulesScreen } from "./org-rules-screen";
import { orgRulesRequestOf } from "./open-org-rules";

export function OrgRulesTab({ metadata }: { metadata?: Record<string, unknown>; tabId?: string }) {
  const request = useMemo(() => orgRulesRequestOf(metadata), [metadata]);
  return <OrgRulesScreen request={request} />;
}
