/**
 * Tells every open PPM that part of the org chart changed (`org:changed` on `/ws/global`). Names
 * only: each view re-reads `GET /api/org`, which is where the live figures come from anyway.
 */
import { broadcastGlobalEvent } from "../../server/ws/global.ts";
import { ORG_CHANGED_EVENT, type OrgChangedEvent } from "../../shared/org.ts";

export function announceOrgChanged(projectNames: string[]): void {
  const event: OrgChangedEvent = { type: ORG_CHANGED_EVENT, projects: [...new Set(projectNames.filter(Boolean))] };
  broadcastGlobalEvent(event);
}
