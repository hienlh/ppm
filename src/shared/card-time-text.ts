/**
 * The time a card was answered or sent, as the user is told it: "14:02" today, "9 Nov 14:02"
 * another day, in the user's zone (Settings). Pure; shared by the card actions and Telegram's copy
 * of a card.
 */
export function cardTimeText(ms: number, now: number, zone?: string): string {
  const fmt = (opts: Intl.DateTimeFormatOptions) => {
    try {
      return new Intl.DateTimeFormat("en-GB", { ...opts, ...(zone ? { timeZone: zone } : {}) }).format(ms);
    } catch {
      return new Intl.DateTimeFormat("en-GB", opts).format(ms);
    }
  };
  const time = fmt({ hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  return dayKey(ms, zone) === dayKey(now, zone) ? time : `${fmt({ day: "numeric", month: "short" })} ${time}`;
}

function dayKey(ms: number, zone?: string): string {
  try {
    return new Intl.DateTimeFormat("en-CA", { year: "numeric", month: "2-digit", day: "2-digit", ...(zone ? { timeZone: zone } : {}) }).format(ms);
  } catch {
    return new Date(ms).toDateString();
  }
}
