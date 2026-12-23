/** A time in a manager's spec records, in the viewing device's zone. */
export const when = (at: number) => new Date(at).toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
