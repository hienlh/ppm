/**
 * The time zones a task's time pickers offer (Remind…, the due time, milestones): this device's
 * zone first by default, then every zone the browser knows.
 */

/** This device's IANA zone (`Asia/Saigon`); UTC when the browser cannot say. */
export function deviceZone(): string {
  try { return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC"; } catch { return "UTC"; }
}

/** Every zone the browser knows, with `current` in the list even when the browser lacks it. */
export function zoneOptions(current: string): string[] {
  let all: string[] = [];
  try { all = (Intl as unknown as { supportedValuesOf?: (k: string) => string[] }).supportedValuesOf?.("timeZone") ?? []; } catch { /* old browser */ }
  return all.includes(current) ? all : [current, ...all];
}

/** A zone as a picker's option names it: `Asia/Saigon (this device)`. */
export function zoneOptionLabel(zone: string): string {
  return zone === deviceZone() ? `${zone} (this device)` : zone;
}
