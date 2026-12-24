/**
 * The words of a card snooze, in the user's zone (Settings → Assistant → Time zone): "back at 16:30 today", "back
 * tomorrow at 09:00", "back Mon 28 Dec 09:00", and the toast "Snoozed until 16:30 today".
 */

/** Year, month, day, weekday and clock of `ms` in `zone` (the browser's zone when it is unknown). */
function parts(ms: number, zone?: string) {
  const make = (timeZone?: string) => new Intl.DateTimeFormat("en-GB", {
    timeZone, year: "numeric", month: "short", day: "numeric", weekday: "short", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
  });
  let format: Intl.DateTimeFormat;
  try { format = make(zone || undefined); } catch { format = make(undefined); }
  const p = Object.fromEntries(format.formatToParts(new Date(ms)).map(x => [x.type, x.value]));
  return { ymd: `${p.year}-${p.month}-${p.day}`, weekday: p.weekday ?? "", day: p.day ?? "", month: p.month ?? "", clock: `${p.hour}:${p.minute}` };
}

/** The calendar day after `ms`'s day in `zone`, as `parts` names a day (counted in days, not 24 hours: a clock change
 * makes a day 23 or 25 hours long). */
function tomorrowYmd(ms: number, zone?: string): string {
  const [y, m, d] = wallTimeFields(ms, zone)[0].split("-").map(Number);
  return parts(Date.UTC(y!, m! - 1, d! + 1, 12), "UTC").ymd;
}

/** When a snooze ends, as a phrase: "16:30 today", "tomorrow at 09:00", "Mon 28 Dec 09:00". */
export function snoozeUntilPhrase(until: number, now: number, zone?: string): string {
  const then = parts(until, zone);
  if (then.ymd === parts(now, zone).ymd) return `${then.clock} today`;
  if (then.ymd === tomorrowYmd(now, zone)) return `tomorrow at ${then.clock}`;
  return `${then.weekday} ${Number(then.day)} ${then.month} ${then.clock}`;
}

/** The line under a snoozed card's title: "back at 16:30 today". */
export function snoozeBackText(until: number, now: number, zone?: string): string {
  const phrase = snoozeUntilPhrase(until, now, zone);
  return phrase.endsWith(" today") ? `back at ${phrase}` : `back ${phrase}`;
}

/** How far `zone` is ahead of UTC at `ms`, in ms. */
function zoneOffset(ms: number, zone?: string): number {
  let format: Intl.DateTimeFormat;
  const options = { year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" } as const;
  try { format = new Intl.DateTimeFormat("en-US", { ...options, timeZone: zone || undefined }); } catch { format = new Intl.DateTimeFormat("en-US", options); }
  const p = Object.fromEntries(format.formatToParts(new Date(ms)).map(x => [x.type, Number(x.value)]));
  return Date.UTC(p.year!, p.month! - 1, p.day!, p.hour!, p.minute!, p.second!) - Math.floor(ms / 1000) * 1000;
}

/** A wall-clock date and time ("2026-12-26", "10:00") in `zone`, as ms; null when either is not one. */
export function zonedWallTimeToMs(ymd: string, hm: string, zone?: string): number | null {
  const d = /^(\d{4})-(\d{2})-(\d{2})$/.exec(ymd);
  const t = /^(\d{2}):(\d{2})$/.exec(hm);
  if (!d || !t) return null;
  const wall = Date.UTC(Number(d[1]), Number(d[2]) - 1, Number(d[3]), Number(t[1]), Number(t[2]));
  // Twice: the offset at the guess may differ from the offset at the answer across a clock change.
  let ms = wall - zoneOffset(wall, zone);
  ms = wall - zoneOffset(ms, zone);
  return Number.isFinite(ms) ? ms : null;
}

/** The date and time fields' values for `ms` in `zone`: ["2026-12-26", "10:00"]. */
export function wallTimeFields(ms: number, zone?: string): [string, string] {
  const shifted = new Date(ms + zoneOffset(ms, zone));
  const pad = (n: number) => String(n).padStart(2, "0");
  return [`${shifted.getUTCFullYear()}-${pad(shifted.getUTCMonth() + 1)}-${pad(shifted.getUTCDate())}`, `${pad(shifted.getUTCHours())}:${pad(shifted.getUTCMinutes())}`];
}

/** The toast after a snooze: "Snoozed until 16:30 today". */
export function snoozedToastText(until: number, now: number, zone?: string): string {
  return `Snoozed until ${snoozeUntilPhrase(until, now, zone).replace(/^tomorrow at /, "tomorrow ")}`;
}
