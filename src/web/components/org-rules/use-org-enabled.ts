/**
 * Whether the agent org chart is on, for a screen that offers something only then. One light read
 * of `GET /api/org` for the project (the same answer the chart uses); false until it answers and
 * when it cannot be read, so a feature that is off never shows a button that would be refused.
 */
import { useEffect, useState } from "react";
import { api } from "@/lib/api-client";

export function useOrgEnabled(projectName: string): boolean {
  const [enabled, setEnabled] = useState(false);
  useEffect(() => {
    let live = true;
    api.get<{ enabled: boolean }>(`/api/org?project=${encodeURIComponent(projectName)}`)
      .then((view) => { if (live) setEnabled(view.enabled === true); })
      .catch(() => { if (live) setEnabled(false); });
    return () => { live = false; };
  }, [projectName]);
  return enabled;
}
