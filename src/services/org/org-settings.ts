/**
 * The agent org chart's switch: the `agent_org` config row, off until the user turns it on (the
 * tour's new-features step, `agent-org-2026-11`). `enabled` stays absent until the user decides,
 * which is how the tour tells "never asked" from "turned off".
 */
import { configService } from "../config.service.ts";

/** True only once the user has turned the feature on. */
export function isOrgEnabled(): boolean {
  return configService.get("agent_org")?.enabled === true;
}

/** The stored choice: true, false, or undefined while the user has not decided. */
export function orgEnabledChoice(): boolean | undefined {
  const enabled = configService.get("agent_org")?.enabled;
  return typeof enabled === "boolean" ? enabled : undefined;
}

export function setOrgEnabled(on: boolean): void {
  configService.set("agent_org", { ...(configService.get("agent_org") ?? {}), enabled: on });
}
