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
  const wasOn = isOrgEnabled();
  configService.set("agent_org", { ...(configService.get("agent_org") ?? {}), enabled: on });
  // A running Telegram bridge shows or hides /team in the bot's menu now. Loaded on use: the
  // bridge imports this file.
  void import("../assistant-telegram/assistant-telegram.service.ts")
    .then(({ assistantTelegramBridge }) => assistantTelegramBridge.refreshCommands())
    .catch(() => {});
  // Turning it on makes each project's manager rules a layer of every agent's rules: say so once.
  if (on && !wasOn) {
    // Loaded on use: the rules code reads the chat registry's tables, which load after this module.
    void import("../org-rules/org-rules-turn-on.ts").then((m) => m.announceRulesInUse()).catch(() => { /* best effort: the switch is on either way */ });
  }
}
