/** Transient account selection status; top-level CLI output ends selection. */
export function accountStatusMessage(event: { type?: string; phase?: string; message?: string; accountLabel?: string; parentToolUseId?: string | null }): string | null | undefined {
  if (event.type === "status_update") {
    if (event.phase === "ready") return null;
    return `${event.message ?? ""}${event.accountLabel ? ` (${event.accountLabel})` : ""}`;
  }
  if (!event.parentToolUseId && ["text", "thinking", "tool_use"].includes(event.type ?? "")) return null;
  return undefined;
}
