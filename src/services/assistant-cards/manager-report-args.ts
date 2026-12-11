/**
 * Reads `report_to_assistant`'s fields into the one shape `fileReport` checks.
 *
 * A Claude tool call writes a string-typed field verbatim and the CLI quotes it, but any other
 * field is spliced into the call's JSON exactly as the model wrote it. When the schema said
 * `draft` was an object and `supersedes` an array, a model that wrote the message itself
 * (`"draft": Thanks, the fix…`) or one bare card id (`"supersedes": 916285e9-…`) produced input
 * the CLI could not parse, and refused it before PPM saw anything — with an error that quotes only
 * the first 200 bytes, so the model could not see what was wrong and sent the same call again.
 * Across this machine's transcripts that was 104 of 114 such failures, almost all of them those
 * two fields. So both are strings now: `draft` is the message, `draft_to` who it goes to, and
 * `supersedes` one id or several separated by commas.
 *
 * The old forms are still read — `draft: { to, text }` and `supersedes: [ids]` — because a chat
 * keeps the schema it started with, Codex calls tools with real JSON, and a model used to the old
 * shape may put it inside the new string (`"draft": "{\"to\":…,\"text\":…}"`).
 */
import { cardRefList } from "../../shared/card-withdraw.ts";

const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);

/** A `{ to, text }` object written inside the `draft` string, or null when the string is the message. */
function draftObjectIn(text: string): Record<string, unknown> | null {
  const t = text.trim();
  if (!t.startsWith("{")) return null;
  try {
    const parsed: unknown = JSON.parse(t);
    // Only the old shape exactly: a message that merely starts with "{" stays the message.
    return isObj(parsed) && typeof parsed.text === "string" && Object.keys(parsed).every((k) => k === "to" || k === "text") ? parsed : null;
  } catch {
    return null;
  }
}

/**
 * The report's fields with `draft`/`draft_to` folded into `draft: { to, text }` and `supersedes`
 * into a list. Anything it cannot read is left as it was, for the field check to name. Idempotent.
 */
export function normalizeReportArgs(raw: Record<string, unknown>): Record<string, unknown> {
  const args = { ...raw };
  // A blank string in an optional string field means "none": refusing a whole urgent report for
  // `"supersedes": ""` would lose it over nothing.
  if (isBlank(args.supersedes)) delete args.supersedes;
  if (isBlank(args.draft_to) && args.draft === undefined) delete args.draft_to;
  if (isBlank(args.draft_link) || args.draft_link === null) delete args.draft_link;
  if (typeof args.supersedes === "string") {
    const list = cardRefList(args.supersedes);
    if (list) args.supersedes = list;
  }
  const to = args.draft_to;
  let draft = args.draft;
  if (typeof draft === "string") {
    draft = draftObjectIn(draft) ?? (typeof to === "string" ? { to, text: draft } : draft);
  }
  if (isObj(draft) && draft.to === undefined && typeof to === "string") draft = { ...draft, to };
  if (draft !== undefined) args.draft = draft;
  // `draft_to` stays only when nothing took it (the check then says it needs a `draft`) or when it
  // names someone else than the draft itself does: the card must never show one recipient while
  // the manager was told another, so the check refuses rather than picking one.
  if (isObj(draft) && (typeof to !== "string" || draft.to === to)) delete args.draft_to;
  return args;
}

const isBlank = (v: unknown): boolean => typeof v === "string" && !v.trim();
