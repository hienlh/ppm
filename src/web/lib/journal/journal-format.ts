/**
 * How the Journal names days and months. A day is a calendar date ("YYYY-MM-DD") on the server's
 * clock, never an instant, so it is formatted at noon UTC and read back in UTC: no zone can move
 * it to the day before.
 */
import type { JournalDayEntry } from "../../../shared/journal";

const at = (day: string) => new Date(`${day}T12:00:00Z`);

/** "Thursday, 27 November 2026". */
export function dayTitle(day: string, locale?: string): string {
  return at(day).toLocaleDateString(locale, { weekday: "long", day: "numeric", month: "long", year: "numeric", timeZone: "UTC" });
}

/** "Today", "Yesterday", or "Thu 27". */
export function dayLabel(day: string, today: string | null, locale?: string): string {
  if (today && day === today) return "Today";
  if (today && day === shiftDay(today, -1)) return "Yesterday";
  return at(day).toLocaleDateString(locale, { weekday: "short", day: "numeric", timeZone: "UTC" });
}

export function shiftDay(day: string, by: number): string {
  const d = at(day);
  d.setUTCDate(d.getUTCDate() + by);
  return d.toISOString().slice(0, 10);
}

/** "2026-11". */
export const monthOf = (day: string): string => day.slice(0, 7);

/** "November 2026". */
export function monthTitle(month: string, locale?: string): string {
  return at(`${month}-15`).toLocaleDateString(locale, { month: "long", year: "numeric", timeZone: "UTC" });
}

/** The days grouped by month, newest month first, in the order given. */
export function groupByMonth(days: readonly JournalDayEntry[]): Array<{ month: string; days: JournalDayEntry[] }> {
  const out: Array<{ month: string; days: JournalDayEntry[] }> = [];
  for (const d of days) {
    const month = monthOf(d.day);
    const last = out[out.length - 1];
    if (last?.month === month) last.days.push(d);
    else out.push({ month, days: [d] });
  }
  return out;
}

/** "14:05" or "27 Nov, 14:05" for a change not made today. */
export function changeTime(ms: number, now = Date.now(), locale?: string): string {
  const d = new Date(ms);
  const sameDay = new Date(now).toDateString() === d.toDateString();
  return sameDay
    ? d.toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" })
    : d.toLocaleString(locale, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
}

/** A chat link PPM writes into a page: `/project/<name>/chat/<provider>/<id>`. */
export function parseChatLink(href: string | null | undefined): { project: string; providerId: string; sessionId: string } | null {
  const m = href?.match(/^\/project\/([^/?#]+)\/chat\/(?:([^/?#]+)\/)?([^/?#]+)$/);
  if (!m) return null;
  try {
    return { project: decodeURIComponent(m[1]!), providerId: m[2] ? decodeURIComponent(m[2]) : "claude", sessionId: decodeURIComponent(m[3]!) };
  } catch {
    return null;
  }
}
