/**
 * A cron (5 fields, or 6 with the seconds first) in words, without React or a cron library: shared
 * by the browser's schedule views and the server's notice about a schedule an AI created, so both
 * describe one schedule alike.
 */
const WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const INT = /^\d+$/;

const pad = (n: string) => n.padStart(2, "0");

/** "1-5" or "1,3,5" as weekday names; null when the field is not a plain list or range of days. */
function weekdayText(field: string): string | null {
  if (field === "1-5") return "weekdays";
  if (field === "0,6" || field === "6,0") return "weekends";
  const days: string[] = [];
  for (const part of field.split(",")) {
    const range = /^(\d)-(\d)$/.exec(part);
    if (range) {
      const [from, to] = [Number(range[1]), Number(range[2])];
      if (from > to || to > 7) return null;
      days.push(`${WEEKDAYS[from % 7]}–${WEEKDAYS[to % 7]}`);
    } else if (/^\d$/.test(part) && Number(part) <= 7) {
      days.push(WEEKDAYS[Number(part) % 7]!);
    } else return null;
  }
  return days.join(", ");
}

/**
 * A step field ("every N", star-slash-N) as N, or null; a step of 1 is every unit, the same as a
 * star. Only a step that divides its range (60 seconds or minutes, 24 hours) fires every N units:
 * star-slash-45 minutes fires at :00 and :45, then :00 again 15 minutes later, so it gets no words.
 */
function step(field: string, range: number): number | null {
  const m = /^\*\/(\d+)$/.exec(field);
  const n = m ? Number(m[1]) : 0;
  return n > 0 && n < range && range % n === 0 ? n : null;
}

const every = (n: number, one: string, many: string) => (n === 1 ? `Every ${one}` : `Every ${n} ${many}`);

/**
 * The minute-and-above fields in words. `sec` is the seconds field of a 6-field cron when it is a
 * plain number other than 0, so a time reads 08:00:30 rather than losing its seconds; null for a
 * 5-field cron or second 0.
 */
function describeFields(min: string, hour: string, dom: string, mon: string, dow: string, sec: string | null): string | null {
  const ss = sec === null ? "" : `:${pad(sec)}`;
  const rest = dom === "*" && mon === "*" && dow === "*";
  if (hour === "*" && rest) {
    if (min === "*") return sec === null ? "Every minute" : `Every minute, at second ${Number(sec)}`;
    const n = step(min, 60);
    if (n !== null) return sec === null ? every(n, "minute", "minutes") : `${every(n, "minute", "minutes")}, at second ${Number(sec)}`;
    if (INT.test(min)) return `Hourly at :${pad(min)}${ss}`;
    return null;
  }
  const hours = step(hour, 24);
  if (hours !== null && rest && INT.test(min)) return `${every(hours, "hour", "hours")} at :${pad(min)}${ss}`;
  if (!INT.test(min) || !INT.test(hour)) return null;
  const at = `${pad(hour)}:${pad(min)}${ss}`;
  if (dom === "*" && mon === "*") {
    if (dow === "*") return `Daily at ${at}`;
    const days = weekdayText(dow);
    return days ? `${days[0]!.toUpperCase()}${days.slice(1)} at ${at}` : null;
  }
  if (dow !== "*" || !INT.test(dom)) return null;
  if (mon === "*") return `Monthly on day ${dom} at ${at}`;
  if (INT.test(mon) && Number(mon) >= 1 && Number(mon) <= 12) return `${MONTHS[Number(mon) - 1]} ${dom} at ${at}`;
  return null;
}

/**
 * A cron in words for the common shapes ("Daily at 08:00", "Every 15 minutes", "Every 3 minutes");
 * the expression itself for anything else, which is never wrong, only less friendly. Takes the
 * 5-field form and the 6-field one a script schedule may use, whose first field is the second.
 */
export function describeCron(expr: string): string {
  const fields = expr.trim().split(/\s+/);
  if (fields.length === 5) {
    const [min, hour, dom, mon, dow] = fields as [string, string, string, string, string];
    return describeFields(min, hour, dom, mon, dow, null) ?? expr;
  }
  if (fields.length !== 6) return expr;
  const [sec, min, hour, dom, mon, dow] = fields as [string, string, string, string, string, string];
  // Sub-minute: only "every second" and "every N seconds" read better than the expression.
  if (min === "*" && hour === "*" && dom === "*" && mon === "*" && dow === "*") {
    if (sec === "*") return "Every second";
    const n = step(sec, 60);
    if (n !== null) return every(n, "second", "seconds");
  }
  if (!INT.test(sec) || Number(sec) > 59) return expr;
  return describeFields(min, hour, dom, mon, dow, Number(sec) === 0 ? null : sec) ?? expr;
}
