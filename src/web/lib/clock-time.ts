/** "21:09": a deadline as the person reads a clock. */
export const clockTime = (ms: number): string => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
