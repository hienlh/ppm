// Session-collaboration e2e, the 03/12/2026 incident (ppm/167): a manager chat must never stand
// still on a card. Run for a Claude and a Codex manager alike.
//
// NB1 — a script schedule proposal (a card only PPM can allow) answers `pending` at once; another
//       chat's message reaches the manager inside the same turn; the user allows the card later in
//       the bar above the composer; the manager is told in a message, and that turn is PPM's
//       (unattended: nothing in it may ask for anything).
// NB2 — a card that does hold the call (creating a chat) is withdrawn when another chat writes:
//       the call returns "Interrupted … NOTHING was done", the manager reads the message in the same
//       turn, and a late press on the withdrawn card does nothing and says so.
import assert from "node:assert/strict";
import { resultOf } from "./session-collab-helpers.mjs";

const SCRIPT = "export default async function main(ctx) {\n  ctx.log(\"review queue checked\");\n}\n";

/** The fixture's records name a Codex chat by the thread id it took on its first turn. */
const sameChat = async (ck, a, b) => a === b || (await ck.canonical(a)) === (await ck.canonical(b));

export async function runNeverBlockedSteps(ctx) {
  for (const provider of ["claude", "codex"]) await runFor(ctx, provider);
}

async function runFor(ctx, provider) {
  const { page, kit, ck } = ctx;
  const manager = await ck.newSession(provider, `Manager ${provider}`);
  const sender = await ck.newSession("claude", `Assistant stand-in ${provider}`);

  // ── NB1 ──
  await kit.scenario(`NB1 ${provider}`, async () => {
    await ck.plan(manager.id, ck.steps(
      { call: "session_schedule_propose_script", args: { name: `Review queue watch ${provider}`, cron: "0 */5 * * * *", script: SCRIPT, permissionMode: "default" } },
      { say: "Proposed the watch; carrying on." },
      { hold: true },
      { say: "Done with the review queue." },
    ));
    const from = (await ck.calls()).length;
    await ck.postRoute("/user-message", { sessionId: manager.id, text: "Set up a watch on the review queue." });
    const [proposed] = await ck.answered(from, 1, (c) => c.tool === "session_schedule_propose_script", 20000);
    const out = resultOf(proposed);
    assert.equal(out?.pending, true, proposed.text);
    const proposeMs = proposed.endedAt - proposed.startedAt;
    assert(proposeMs < 5000, `the proposal answered in ${proposeMs} ms, not at once`);
    kit.record(`NB1 ${provider}: propose_script answered pending in ${proposeMs} ms (card ${out.card})`);

    // Another chat (standing in for the PPM Assistant) writes while the card waits.
    await ck.plan(sender.id, ck.steps(
      { call: "send_to_session", args: { session_id: manager.id, message: "Status of the review queue?" } },
      { say: "Asked the manager." },
    ));
    const fromSend = (await ck.calls()).length;
    const sentAt = Date.now();
    await ck.postRoute("/user-message", { sessionId: sender.id, text: "Ask the manager for the review queue status." });
    const [sent] = await ck.answered(fromSend, 1, (c) => c.tool === "send_to_session", 20000);
    const sendOut = resultOf(sent);
    assert.notEqual(sendOut?.delivered, "queued", sent.text);
    assert.equal(sendOut?.waitingBehindCard, undefined, sent.text);
    const read = await kit.until("the manager read the message in its running turn", async () => {
      for (const s of await ck.sends()) {
        if (s.kind === "read_in_turn" && /Status of the review queue/.test(s.content) && await sameChat(ck, s.sessionId, manager.id)) return s;
      }
      return null;
    }, 15000);
    kit.record(`NB1 ${provider}: the message was "${sendOut.delivered}" and read in the manager's turn ${read.at - sentAt} ms after it was sent`);

    // The user allows the card in PPM, in the bar above the manager's composer.
    await ck.show(page, [manager]);
    const bar = page.locator("[data-deferred-approvals]:visible").first();
    await bar.waitFor({ timeout: 20000 });
    await bar.screenshot({ path: `${ctx.artifacts}/NB1-${provider}-deferred-card-desktop.png` });
    await kit.shot(page, `NB1-${provider}-manager-chat-desktop`);
    await shootPhone(ctx, manager, `NB1-${provider}-deferred-card-phone-390`);
    await bar.getByRole("button", { name: "Allow once" }).click();
    await bar.waitFor({ state: "detached", timeout: 15000 }).catch(() => bar.waitFor({ state: "hidden", timeout: 5000 }));

    // The outcome is a message from PPM, read once the running turn ends; that turn is PPM's.
    await ck.plan(manager.id, ck.steps(
      { call: "session_schedule_propose_script", args: { name: `Second watch ${provider}`, cron: "0 */7 * * * *", script: SCRIPT } },
      { say: "Noted the schedule." },
    ));
    const fromResult = (await ck.calls()).length;
    await ck.release(manager.id);
    const told = await kit.until("the manager was told the outcome as a message", async () => {
      for (const s of await ck.sends()) {
        if (/created as schedule #\d+/.test(s.content) && await sameChat(ck, s.sessionId, manager.id)) return s;
      }
      return null;
    }, 20000);
    const [second] = await ck.answered(fromResult, 1, (c) => c.tool === "session_schedule_propose_script", 20000);
    assert.equal(second.isError, true, second.text);
    assert.match(second.text, /unattended/, second.text);
    kit.record(`NB1 ${provider}: outcome delivered as a ${told.kind} message; a proposal in that turn was refused as unattended`);
  });

  // ── NB2 ──
  await kit.scenario(`NB2 ${provider}`, async () => {
    await ck.release(manager.id);
    await kit.until("manager idle", async () => { const l = await ck.live(manager.id); return !l || l.phase === "idle"; }, 15000);
    await ck.plan(manager.id, ck.steps(
      { call: "create_session", args: { title: `Helper ${provider}`, task: "Summarise the review queue, then reply to me." } },
      { say: "Back from the card." },
      { hold: true },
    ));
    const from = (await ck.calls()).length;
    await ck.postRoute("/user-message", { sessionId: manager.id, text: "Open a helper chat for the queue." });
    const requestId = await kit.until("the create card waits", async () => (await ck.route(`/pending-card?sessionId=${encodeURIComponent(manager.id)}`)).requestId, 20000);

    await ck.plan(sender.id, ck.steps(
      { call: "send_to_session", args: { session_id: manager.id, message: "Any news on the queue?" } },
      { say: "Asked again." },
    ));
    await ck.postRoute("/user-message", { sessionId: sender.id, text: "Ask the manager again." });
    const [created] = await ck.answered(from, 1, (c) => c.tool === "create_session", 20000);
    assert.match(created.text, /Interrupted:.*NOTHING was done/s, created.text);
    await kit.until("the manager read the message after the card was withdrawn", async () => {
      for (const s of await ck.sends()) {
        if (/Any news on the queue/.test(s.content) && await sameChat(ck, s.sessionId, manager.id)) return true;
      }
      return false;
    }, 15000);
    // A press on the withdrawn card, as from a tab left open: nothing done, and it says so.
    const late = await fetch(`${ctx.web}/api/sessions-collab/approvals/${encodeURIComponent(requestId)}`, {
      method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ answer: "allow_once" }),
    });
    const lateBody = await late.json();
    assert.equal(late.status, 409, JSON.stringify(lateBody));
    assert.match(JSON.stringify(lateBody), /withdrawn|replaced/);
    assert.equal((await ck.listed()).some((s) => s.title === `Helper ${provider}`), false, "no chat was created");
    kit.record(`NB2 ${provider}: the card was withdrawn by the message (${created.endedAt - created.startedAt} ms after the call); a late press answered 409`);
    await ck.release(manager.id);
  });
}

async function shootPhone(ctx, chat, name) {
  const phone = await ctx.browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2, serviceWorkers: "block" });
  try {
    await phone.addInitScript(ctx.pageInit);
    const p = await phone.newPage();
    await p.goto(`${ctx.web}/project/alpha`);
    await ctx.ck.show(p, [chat]);
    const later = p.getByRole("button", { name: "Later", exact: true });
    for (let i = 0; i < 5 && await later.first().isVisible().catch(() => false); i++) { await later.first().click(); await p.waitForTimeout(300); }
    await p.locator("[data-deferred-approvals]:visible").first().waitFor({ timeout: 20000 });
    await p.screenshot({ path: `${ctx.artifacts}/${name}.png` });
  } finally {
    await phone.close();
  }
}
