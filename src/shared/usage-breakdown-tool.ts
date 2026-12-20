/**
 * `usage_breakdown`: where Claude tokens went over the last hours, by project, chat, model or account.
 * ppm-rs serves it to every chat on the tab server (`ppm-server/src/usage_breakdown/`), and `ppm usage` reads the same answer.
 */
export const USAGE_BREAKDOWN_TOOL = "usage_breakdown";
export const USAGE_GROUPS = ["project", "chat", "model", "account"] as const;
