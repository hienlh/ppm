/**
 * How a free reset's expiry is worded, in one place so the account card, the Use sheet, the
 * confirmations, Switch account and the Codex chip all say the same thing.
 *
 * An expiry is a deadline, so it reads "expires Dec 25, 07:59 · 12h left": the moment in the
 * viewer's own time zone (24-hour clock, the same as the usage reset clocks) and what is left.
 * Under 48 hours the time left is counted in hours (minutes under one hour) and never rounded up
 * to a day: "1 day" for a reset that lapses in 13 hours hid how soon it ran out. From 48 hours on
 * it is counted in whole days, rounded down so it never promises more than is left.
 *
 * Pure and free of React so it can be unit tested with a fixed clock.
 */

/** Under this many hours left, the countdown is in hours. */
export const EXPIRY_HOURS_BELOW = 48;
/** Within this many days an expiry is drawn as a warning. */
export const EXPIRES_SOON_DAYS = 7;

const HOUR_MS = 3_600_000;
const DAY_MS = 86_400_000;

/** "Dec 25, 07:59", with the year when it is not this one ("Mar 9, 2027, 07:59"). */
export function expiryMoment(iso: string, now = Date.now()): string {
  const d = new Date(iso);
  const sameYear = d.getFullYear() === new Date(now).getFullYear();
  return d.toLocaleString("en-US", {
    month: "short", day: "numeric", ...(sameYear ? {} : { year: "numeric" }),
    hour: "2-digit", minute: "2-digit", hourCycle: "h23",
  });
}

/** "Dec 25", with the year when it is not this one — the date alone, for a far-off expiry. */
export function expiryDay(iso: string, now = Date.now()): string {
  const d = new Date(iso);
  const sameYear = d.getFullYear() === new Date(now).getFullYear();
  return d.toLocaleDateString("en-US", { month: "short", day: "numeric", ...(sameYear ? {} : { year: "numeric" }) });
}

/** What is left: "12h left", "42m left", "75 days left", "Expired". Null when the time is unreadable. */
export function expiryLeft(iso: string, now = Date.now()): string | null {
  const at = Date.parse(iso);
  if (!Number.isFinite(at)) return null;
  const ms = at - now;
  if (ms <= 0) return "Expired";
  if (ms >= EXPIRY_HOURS_BELOW * HOUR_MS) {
    const days = Math.floor(ms / DAY_MS);
    return `${days} day${days === 1 ? "" : "s"} left`;
  }
  if (ms >= HOUR_MS) return `${Math.floor(ms / HOUR_MS)}h left`;
  return `${Math.max(1, Math.floor(ms / 60_000))}m left`;
}

/** Whether the expiry is close enough to be drawn as a warning (or has passed). */
export function expiresSoon(iso: string, now = Date.now()): boolean {
  const at = Date.parse(iso);
  return Number.isFinite(at) && at - now <= EXPIRES_SOON_DAYS * DAY_MS;
}

/**
 * The full line: "expires Dec 25, 07:59 · 12h left", "expires Mar 9, 2027 · 75 days left",
 * "expired Dec 24, 03:00". Without a moment, "No expiry" — or "expiry unknown" when `unknown` says the
 * reset does have one that the reading did not carry (Codex lists only the soonest credit's).
 *
 * `compact` (the card's narrow lines and Switch account) drops the time of day once the expiry is
 * 48 hours or more away, where the day is enough; the Use sheet and the confirmations never do.
 */
export function formatResetExpiry(
  iso: string | null | undefined,
  opts: { now?: number; compact?: boolean; unknown?: boolean } = {},
): string {
  const now = opts.now ?? Date.now();
  const none = opts.unknown ? "expiry unknown" : "No expiry";
  if (!iso) return none;
  const at = Date.parse(iso);
  if (!Number.isFinite(at)) return none;
  if (at <= now) return `expired ${expiryMoment(iso, now)}`;
  const far = at - now >= EXPIRY_HOURS_BELOW * HOUR_MS;
  const when = opts.compact && far ? expiryDay(iso, now) : expiryMoment(iso, now);
  return `expires ${when} · ${expiryLeft(iso, now)}`;
}
