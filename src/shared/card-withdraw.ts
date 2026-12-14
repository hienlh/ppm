/**
 * Withdrawing and replacing cards: a manager chat's (or the PPM Assistant's) way to take back a
 * card it sent that a newer card replaced, or that the user handled elsewhere. One switch in
 * Settings → Tools (`report_withdraw`) turns the whole of it on or off — the tool, the
 * `supersedes` and `task` fields of `report_to_assistant`, the Assistant's `card_withdraw`, the
 * reminders PPM adds to a manager's report, digest and task close, and dropping a closed task's
 * done and failed cards. On by default (no feature introduction: nothing is asked after an
 * upgrade); the user turns it off there.
 */
export const REPORT_WITHDRAW_TOOL = "report_withdraw";

/**
 * A manager rewrites its own open decision card instead of filing another about the same matter
 * (`report_update`): the card's version goes up, its old buttons stop working, and the user is told
 * once. On by default, like withdrawal; the user turns it off in Settings → Tools.
 */
export const REPORT_UPDATE_TOOL = "report_update";

/** The card tools' switches: withdrawal (one, for the whole feature) and updating a card in place. */
export const CARD_TOOLS = [REPORT_WITHDRAW_TOOL, REPORT_UPDATE_TOOL] as const;

/** Most cards one call names. */
export const WITHDRAW_CARDS_MAX = 5;

/**
 * The card ids a tool field names, as a list, or null when it names none in a shape we read.
 * `report_to_assistant`'s `supersedes` is a string field: a Claude tool call writes a
 * string-typed value verbatim and quotes it for the model, but splices any other value into the
 * call's JSON as written, so a schema saying "array" let a model that wrote one bare id
 * (`"supersedes": 916285e9-…`) produce input that never parsed. So a string is the field's form —
 * one id, several separated by commas or spaces, or the text of a JSON array — and a real array
 * (an older chat's schema, Codex) is still read.
 */
export function cardRefList(raw: unknown): string[] | null {
  if (Array.isArray(raw)) return raw.every((r) => typeof r === "string") ? raw as string[] : null;
  if (typeof raw !== "string") return null;
  const text = raw.trim();
  if (text.startsWith("[")) {
    try {
      const parsed: unknown = JSON.parse(text);
      return Array.isArray(parsed) && parsed.every((r) => typeof r === "string") ? parsed as string[] : null;
    } catch { /* not JSON: read it as a list of ids below */ }
  }
  const tokens = text.replace(/^\[|\]$/g, "").split(/[\s,;]+/).map((r) => r.replace(/^["'`]+|["'`]+$/g, "")).filter(Boolean);
  // A card is named by its id or an 8+ character prefix of it: when some words look like that,
  // the rest are prose around them ("916285e9 — the question changed"), not more cards.
  const ids = tokens.filter((t) => CARD_REF_SHAPE.test(t));
  return [...new Set(ids.length ? ids : tokens)];
}

/** What a card id or an id prefix looks like (`card-withdraw.ts` resolves them). */
const CARD_REF_SHAPE = /^[0-9a-f][0-9a-f-]{7,35}$/i;
