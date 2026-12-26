/**
 * Exact reset moments for Settings → Accounts: "Sat 26 Dec 00:15" in the viewer's zone, 24-hour.
 *
 * Always built from the absolute `resetsAt`, never from `resetsInMinutes/Hours`: those are worked
 * out when usage was read and go stale while the page stays open. The countdown is only the
 * secondary text ("in 9h 50m"), from the same timestamp.
 */
import { formatResetCountdown } from "../../components/settings/accounts/account-usage-format";

/** `timeZone` is for tests; the app always uses the viewer's own zone. */
export interface ZoneOption { timeZone?: string }

function parts(iso: string, opts: Intl.DateTimeFormatOptions, zone: ZoneOption): Record<string, string> | null {
  const at = new Date(iso);
  if (!Number.isFinite(at.getTime())) return null;
  const out: Record<string, string> = {};
  for (const p of new Intl.DateTimeFormat("en-US", { ...opts, timeZone: zone.timeZone }).formatToParts(at)) out[p.type] = p.value;
  return out;
}

/** "Sat 26 Dec 00:15"; null when there is no valid time. */
export function formatResetDateTime(iso: string | null | undefined, zone: ZoneOption = {}): string | null {
  if (!iso) return null;
  const p = parts(iso, { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit", hourCycle: "h23" }, zone);
  return p ? `${p.weekday} ${p.day} ${p.month} ${p.hour}:${p.minute}` : null;
}

/** "Sat 00:15", for the phone row where width is short. */
export function formatResetDayTime(iso: string | null | undefined, zone: ZoneOption = {}): string | null {
  if (!iso) return null;
  const p = parts(iso, { weekday: "short", hour: "2-digit", minute: "2-digit", hourCycle: "h23" }, zone);
  return p ? `${p.weekday} ${p.hour}:${p.minute}` : null;
}

/** "Thu 31 Dec", for when a free reset lapses. */
export function formatDay(iso: string | null | undefined, zone: ZoneOption = {}): string | null {
  if (!iso) return null;
  const p = parts(iso, { weekday: "short", day: "numeric", month: "short" }, zone);
  return p ? `${p.weekday} ${p.day} ${p.month}` : null;
}

/** "in 9h 50m", "in 2d 3h", "now"; null when there is no valid time. */
export function formatTimeLeft(iso: string | null | undefined, now = Date.now()): string | null {
  return formatResetCountdown(iso, now);
}

/** Whole days from now until `iso`, rounded down; null when there is no valid time. */
export function daysLeft(iso: string | null | undefined, now = Date.now()): number | null {
  const at = iso ? Date.parse(iso) : Number.NaN;
  return Number.isFinite(at) ? Math.floor((at - now) / 86_400_000) : null;
}

/** The viewer's zone as the table footer names it: "GMT+7". */
export function zoneLabel(zone: ZoneOption = {}, now = Date.now()): string {
  const p = new Intl.DateTimeFormat("en-US", { timeZoneName: "shortOffset", timeZone: zone.timeZone }).formatToParts(new Date(now));
  return p.find((x) => x.type === "timeZoneName")?.value ?? "local time";
}
