// Runs a card-action scenario through the pinned TypeScript service (b22b8718 at ~/Projects/ppm) and prints the trace: what each
// action answered, what it forwarded or asked the chats, and every card's state after it. The cards are the real card store on a
// scratch database; the chats, the forward and the clock are fakes.
// Usage: PPM_HOME=$(mktemp -d) TZ=UTC bun card-actions-trace.ts card-actions-traces/<name>.json > card-actions-traces/<name>.golden.json
// The Rust actions (ppm-server/src/assistant/card_actions.rs, `card_actions_trace` tests) replay the same scenario against an
// in-memory store and must print the same. A string written as {"$repeat": ["ab ", 3]} stands for "ab ab ab ".
import { readFileSync } from "node:fs";

const REF = "/home/thawngho/Projects/ppm";
await import(`${REF}/tests/test-setup.ts`);
const { createAssistantCards } = await import(`${REF}/src/services/assistant-cards/assistant-cards.service.ts`);
const { answerCard, dismissCard, restoreCard } = await import(`${REF}/src/services/assistant-cards/assistant-card-actions.ts`);
const { okCard, chooseCardOption, replyToCard } = await import(`${REF}/src/services/assistant-cards/card-reply-actions.ts`);
const { repliesToManager } = await import(`${REF}/src/services/assistant-cards/forward-verbatim.ts`);

const scenario = JSON.parse(readFileSync(process.argv[2]!, "utf8"), (_key, value) =>
  value && typeof value === "object" && Array.isArray(value.$repeat) ? String(value.$repeat[0]).repeat(value.$repeat[1]) : value) as {
  start: number; zone?: string; steps: Array<Record<string, any>>;
};

let t = scenario.start;
const cards = createAssistantCards({
  now: () => t,
  projects: () => [{ name: "ppm", path: "/work/ppm" }, { name: "other", path: "/work/other" }],
  announce: () => {},
});

const ids = new Map<string, string>();
const labelOf = new Map<string, string>();
const idOf = (label: string): string => ids.get(label) ?? "00000000-0000-0000-0000-000000000000";
/** Every card id in the output goes by its label, so the run does not depend on the ids the store made up. */
const named = <T>(value: T): T => {
  let text = JSON.stringify(value);
  for (const [id, label] of labelOf) text = text.split(id).join(`<${label}>`);
  return JSON.parse(text);
};

let chatsAvailable = true;
let outcomes: string[] = [];
let forwardResults: any[] = [];
let checker = false;
let started = new Set<string>();
const calls: any[] = [];

const control = {
  answerApproval(sessionId: string, requestId: string, answer: unknown, by: string) {
    calls.push({ chat: "answerApproval", sessionId, requestId, answer, by });
    return outcomes.shift() ?? "answered";
  },
};

const defaultForward = (card: any) => (repliesToManager(card)
  ? { ok: true, to: "manager", projectName: "ppm", sessionId: "mgr-1", delivered: "inserted", clientMessageId: "card-fixed" }
  : { ok: true, to: "assistant" });

const replyDeps = () => ({
  cards,
  now: () => t,
  zone: () => scenario.zone,
  forward: async (card: any, text: string, how: any) => {
    calls.push({
      forward: labelOf.get(card.id), text,
      how: {
        actor: how.actor, ok: how.ok ?? false, choice: how.choice ?? null, draftSha256: how.draftSha256 ?? null, draftTo: how.draftTo ?? null,
        supersede: how.supersede, followUp: how.followUp ?? null,
        images: (how.images ?? []).map((i: any) => ({ mediaType: i.mediaType, bytes: i.bytes.length })), voice: how.voice ?? null,
      },
    });
    return forwardResults.shift() ?? defaultForward(card);
  },
  turnStarted: (clientMessageId: string) => started.has(clientMessageId),
  ...(checker ? {
    wakeForCheckerCard: async (card: any, actor: any) => {
      calls.push({ wake: labelOf.get(card.id), actor });
      return forwardResults.shift() ?? { ok: true, to: "manager", projectName: card.projectName ?? "", sessionId: "mgr-1", delivered: "started", clientMessageId: "card-wake" };
    },
  } : {}),
});

const actionDeps = () => ({ cards, control: () => (chatsAvailable ? control as any : null), now: () => t });

const stateOf = (label: string) => {
  const card = cards.get(idOf(label));
  return card ? named(card) : null;
};

const out: any[] = [];
const last = new Map<string, unknown>();
for (const [n, step] of scenario.steps.entries()) {
  const label: string | undefined = step.card;
  let result: any = undefined;
  switch (step.op) {
    case "card": {
      const card = cards.create({
        kind: step.kind, projectName: step.projectName ?? null, projectPath: step.projectName ? `/work/${step.projectName}` : null,
        sessionId: step.session ?? null, title: step.title, body: step.body ?? "", payload: step.payload ?? {},
      });
      ids.set(step.label, card.id);
      labelOf.set(card.id, step.label);
      break;
    }
    case "time": t = step.at; break;
    case "advance": t += step.ms; break;
    case "chats": chatsAvailable = step.available ?? true; outcomes = step.outcomes ?? []; break;
    case "forward": forwardResults = step.results ?? []; checker = step.checker === true; break;
    case "started": started = new Set(step.ids ?? []); break;
    case "transition": result = cards.transition(idOf(label!), step.to, step.answer ?? null).ok; break;
    case "reopen": result = cards.reopen(idOf(label!), step.note); break;
    case "amend": result = cards.amendAnswer(idOf(label!), step.patch); break;
    case "answer": result = answerCard(idOf(label!), step.body, actionDeps()); break;
    case "dismiss": result = dismissCard(idOf(label!), actionDeps()); break;
    case "restore": result = restoreCard(idOf(label!), actionDeps()); break;
    case "ok": result = await okCard(idOf(label!), step.body, step.actor ?? { channel: "ppm" }, replyDeps()); break;
    case "choose": result = await chooseCardOption(idOf(label!), step.body, step.actor ?? { channel: "ppm" }, replyDeps()); break;
    case "reply": result = await replyToCard(idOf(label!), step.body, step.actor ?? { channel: "ppm" }, replyDeps()); break;
    default: throw new Error(`unknown op ${step.op}`);
  }
  // Only the cards that differ from the step before are written, so the trace stays readable.
  const state: Record<string, unknown> = {};
  for (const l of ids.keys()) {
    const now = stateOf(l);
    if (JSON.stringify(now) !== JSON.stringify(last.get(l))) state[l] = now;
    last.set(l, now);
  }
  out.push({ step: n, op: step.op, result: result === undefined ? null : named(result), calls: calls.splice(0), changed: state });
}
// Written whole before exiting: a pipe holds only 64 KB, and exiting first cuts the rest off.
process.stdout.write(`${JSON.stringify(out, null, 1)}\n`, () => process.exit(0));
