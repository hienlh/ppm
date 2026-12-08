// Paired fixture (ppm/73): what a browser's answer to a card carries on /ws/chat (`approval_response`), sent to both
// servers over real Claude turns that the scripted Anthropic API drives (`TOOL:` / `RUN:` lines), and compared by
// the frames the socket gets back, the tool result the model then reads, and the history.
//   - `answersById`: the question card's answers keyed by question id (the web client's form, use-chat.ts);
//   - `reason` beside a denial (the TS handler reads none: it must change nothing on either side);
//   - `data`: a denial's instructions.
// Run it with the SDK host off and on: run-p1.sh basic-chat-ws-answers, and PPM_RS_SDK_HOST=1 run-p1.sh … .
import { mkdirSync } from "node:fs";
import { call, check, HOMES } from "/contracts/basic-lib.mjs";
import { SIDES, masks, view, same, verdict, finish, fixture, idle, open, make as makeIn } from "/contracts/basic-chat-ws-lib.mjs";

const roots = { ts: "/scratch/wsa/ts/proj", rs: "/scratch/wsa/rs/proj" };
for (const p of Object.values(roots)) mkdirSync(p, { recursive: true });
for (const side of SIDES) {
  const base = "/scratch/wsa/" + side;
  masks[side].push([base + "/", "@P/"], ["-scratch-wsa-" + side + "-", "@P-"], [HOMES[side] + "/", "@H/"]);
  await call(side, "/api/projects", "POST", { path: roots[side], name: "proj" });
}
const make = (label) => makeIn(label, "proj", "Answers");

const OUTCOME = new Set(["message_accepted", "message_rejected", "error", "approval_request", "approval_resolved", "approval_stale", "done"]);
// A card's `questions` and `rule`, and its `origin`, are compared on their own, so
// the rest of the card still has to match.
const outcome = (frames) => frames.filter((f) => OUTCOME.has(f.type)).map((f) => {
  if (f.type === "done") return { type: "done", resultSubtype: f.resultSubtype ?? null };
  if (f.type === "approval_request") { const { questions: _q, rule: _r, origin: _o, ...rest } = f; return rest; }
  return f;
});
const cards = (frames) => frames.filter((f) => f.type === "approval_request");
const cardExtras = (frames) => cards(frames).map((f) => ({ questions: f.questions ?? null, rule: f.rule ?? null }));
const cardOrigin = (frames) => cards(frames).map((f) => f.origin ?? null);
const history = async (side, id) => {
  const r = await call(side, "/api/project/proj/chat/sessions/" + id + "/messages");
  return (r.body.data?.messages ?? r.body.data ?? []).map((m) => ({ role: m.role, content: m.content, events: m.events }));
};

/**
 * One case: send `prompt` (a scripted tool call), wait for its card, answer it with `answer(card, sock)` (the frame
 * written inline, so ws-client-fields-coverage.ts sees it), and compare the frames, the tool results the model got
 * back and the history.
 */
async function cardCase(label, prompt, answer, { mode = "default" } = {}) {
  const ids = await make(label.toUpperCase().replace(/[^A-Z]+/g, "_"));
  const got = {};
  for (const side of SIDES) {
    await fixture("/reset", {});
    const sock = await open(side, "proj", ids[side]);
    await sock.until((f) => f.type === "session_state", 10000);
    sock.send({ type: "message", clientMessageId: crypto.randomUUID(), content: prompt, permissionMode: mode });
    const card = await sock.until((f) => f.type === "approval_request", 40000);
    if (card) answer(card, sock);
    const done = await sock.until((f) => f.type === "done", 40000);
    await Bun.sleep(400);
    sock.close();
    await idle(label + " (" + side + ")");
    const requests = (await fixture("/requests")).requests ?? [];
    got[side] = {
      card: !!card,
      done: !!done,
      frames: view(side, outcome(sock.frames)),
      extras: view(side, cardExtras(sock.frames)),
      origin: cardOrigin(sock.frames),
      // A later request carries the earlier results again; each result once, in order.
      results: view(side, [...new Map(requests.flatMap((r) => r.results ?? []).map((r) => [r.toolUseId, { isError: r.isError, text: r.text }])).values()]),
      history: view(side, await history(side, ids[side])),
    };
  }
  console.log("RESULTS " + label + " " + JSON.stringify({ ts: got.ts.results, rs: got.rs.results }));
  // Never KNOWN (plain checks): a ppm-rs that shows no card, hangs or crashes must be red.
  check(label + ": a card on both", got.ts.card && got.rs.card, { ts: got.ts.card, rs: got.rs.card });
  check(label + ": the turn ends on both", got.ts.done && got.rs.done, { ts: got.ts.done, rs: got.rs.done });
  same(label + ": the frames back", got.ts.frames, got.rs.frames);
  same(label + ": the card's questions and rule", got.ts.extras, got.rs.extras);
  same(label + ": the card's origin", got.ts.origin, got.rs.origin);
  same(label + ": what the model read back", got.ts.results, got.rs.results);
  same(label + ": the history", got.ts.history, got.rs.history);
}

const ask = "TOOL: " + JSON.stringify({
  name: "AskUserQuestion",
  input: {
    questions: [
      { question: "Which port should we bind?", header: "Port", options: [{ label: "8080", description: "Default" }, { label: "9090", description: "Alt" }], multiSelect: false },
      { question: "Which checks run?", header: "Checks", options: [{ label: "lint", description: "Lint" }, { label: "test", description: "Tests" }], multiSelect: true },
    ],
  },
});
await cardCase("answersById: a choice per question", ask, (card, s) => s.send({ type: "approval_response", requestId: card.requestId, approved: true, answersById: { q1: ["9090"], q2: ["lint", "test"] } }));
await cardCase("answersById: a typed answer", ask, (card, s) => s.send({ type: "approval_response", requestId: card.requestId, approved: true, answersById: { q1: ["port 7000 please"], q2: ["test"] } }));
await cardCase("answersById: an unknown question id and a bad shape", ask, (card, s) => s.send({ type: "approval_response", requestId: card.requestId, approved: true, answersById: { q9: ["x"], q1: "9090" } }));
await cardCase("answersById: a question skipped", ask, (card, s) => s.send({ type: "approval_response", requestId: card.requestId, approved: false, answersById: { q1: ["8080"] } }));
await cardCase("reason: beside a denied command", "RUN: rm -rf /scratch/wsa/ts-and-rs-none-1", (card, s) => s.send({ type: "approval_response", requestId: card.requestId, approved: false, reason: "not now" }));
await cardCase("reason and data: a denial with instructions", "RUN: rm -rf /scratch/wsa/ts-and-rs-none-2", (card, s) => s.send({ type: "approval_response", requestId: card.requestId, approved: false, reason: "no", data: { message: "use the other script" } }));
await cardCase("reason: beside an allowed command", "RUN: rm -rf /scratch/wsa/ts-and-rs-none-3", (card, s) => s.send({ type: "approval_response", requestId: card.requestId, approved: true, reason: "fine" }));

finish("basic-chat-ws-answers");
