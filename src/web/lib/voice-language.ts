/**
 * The language the chat mic listens for when nothing names one: the browser's own. A voice message leaves it out
 * instead, so the server uses Settings → Voice (and Whisper detects it when that names none).
 */

/** The browser's language as a two-letter code for Whisper (`en`, `vi`), or `auto` when it names none we can use. */
export function browserLanguage(nav: { language?: string } | undefined = typeof navigator === "undefined" ? undefined : navigator): string {
  const two = (nav?.language ?? "").slice(0, 2).toLowerCase();
  return /^[a-z]{2}$/.test(two) ? two : "auto";
}

/** The browser's language as a BCP 47 tag for the browser's own recogniser (`en-US`), `en-US` when it names none. */
export function browserLocale(nav: { language?: string } | undefined = typeof navigator === "undefined" ? undefined : navigator): string {
  const tag = nav?.language ?? "";
  return /^[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8})*$/.test(tag) ? tag : "en-US";
}
