/**
 * The header line of the PPM Assistant's `card_lookup` (`assistant-card-lookup-tool.ts`): one card
 * looked up — its title and how the user answered it, with Open chat for the chat it came from —
 * or the list of the cards the user answered last.
 *
 * Everything comes from an AI or from a tool's output, so every field is checked; a refusal (plain
 * text) or an answer of another shape gives a line from the input alone.
 */
import { isObj, joinParts, jsonAnswer, labelFor, oneLine, plural, str, type Args, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

const PROVIDER_FREE_SESSION = /^[A-Za-z0-9_-]{1,128}$/;

/** How the user answered, in a few words, from the tool's `answer` facts; undefined when there is none. */
export function cardAnswerWords(answer: unknown): string | undefined {
  if (!isObj(answer)) return undefined;
  const what = str(answer.what);
  const label = str(answer.label);
  switch (what) {
    case "ok": return "OK";
    case "choice": return label ? `chose “${oneLine(label, 40)}”` : "chose a choice";
    case "reply": return "replied";
    case "allowed": return "allowed";
    case "denied": return "denied";
    case "answered": return "answered";
    case "skipped": return "skipped";
    case "dismissed": return "dismissed";
    case "withdrawn": return "withdrawn";
    default: return undefined;
  }
}

function cardRef(args: Args): string | undefined {
  const ref = str(args.card);
  return ref ? oneLine(ref.slice(0, 8), 8) : undefined;
}

function lookup(ctx: PpmToolContext): PpmToolSummary {
  const answer = jsonAnswer(ctx.text);
  const ref = cardRef(ctx.args);
  if (!ref) {
    const list = Array.isArray(answer?.answered) ? answer.answered.filter(isObj) : null;
    if (list) {
      const latest = list[0];
      const title = str(latest?.title);
      return {
        label: "Listed answered cards",
        detail: list.length ? joinParts(title && `latest: “${oneLine(title, 50)}”`, cardAnswerWords(latest?.answer)) : "none yet",
        badge: plural(list.length, "card"),
      };
    }
    return { label: labelFor(ctx, "List answered cards", "Listed answered cards") };
  }
  const matches = Array.isArray(answer?.matches) ? answer.matches.filter(isObj) : null;
  if (matches) return { label: "Looked up card", detail: `${ref}…: several cards match`, badge: `${matches.length} ${matches.length === 1 ? "match" : "matches"}` };
  const card = isObj(answer?.card) ? answer.card : null;
  if (card) {
    const title = str(card.title);
    const chat = str(card.chat);
    const project = str(card.project);
    return {
      label: "Looked up card",
      detail: joinParts(title ? `“${oneLine(title, 60)}”` : ref, cardAnswerWords(card.answer) ?? (str(card.status) === "open" ? "still waiting" : undefined)),
      ...(chat && PROVIDER_FREE_SESSION.test(chat) ? { session: { sessionId: chat, ...(project ? { project } : {}) } } : {}),
    };
  }
  return { label: labelFor(ctx, "Look up card", "Looked up card"), detail: ref };
}

/** The line for one of these tools, or null for any other tool. */
export function assistantCardToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  if (ctx.tool === "card_replies_list") return { label: labelFor(ctx, "Read card requests", "Read card requests"), detail: str(ctx.args.card) };
  if (ctx.tool === "card_reply_control") return { label: labelFor(ctx, "Manage card request", "Updated card request"), detail: joinParts(str(ctx.args.action), str(ctx.args.card)) };
  return ctx.tool === "card_lookup" ? lookup(ctx) : null;
}
