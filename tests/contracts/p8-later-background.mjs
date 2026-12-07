// ppm/40, paired TS-vs-Rust: a `later` message (a spec approval, a REST send) waits for the running turn to end, and
// only for that. A Claude turn can end while one of its background tasks (`run_in_background`) still runs; the CLI
// is idle then and TS's `later` push runs at once. Rust held the message in its own queue until the background task
// ended (socket.rs `if !live_tasks.is_empty(){continue;}`), so a chat showed "1 queued · sent when the AI is ready"
// for as long as the task ran.
// Also checked: the task's end still reaches the same chat once, after the queued messages ran.
// And, apart from the comparison: TS refuses a REST message whose next turn already belongs to someone else
// (`BUSY_QUEUED`), which Rust does not do yet (known gap G14, ppm/43).
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { PORTS, call, check, finish, tokens } from "/contracts/basic-lib.mjs";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(fn, what, ms = 10000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (fn()) return true;
    await sleep(40);
  }
  return false;
}
const texts = (frames) => frames.filter((f) => f.type === "text").map((f) => f.content).join("");

/** A chat in project `bgq` with its socket open: `later` sends over the socket, `rest` over `POST /messages`. */
async function openChat(side, title) {
  const sess = (await call(side, "/api/project/bgq/chat/sessions", "POST", { providerId: "claude", title })).body.data.id;
  const frames = [];
  const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/project/bgq/chat/${sess}?providerId=claude&token=${encodeURIComponent(tokens[side])}`);
  ws.onmessage = (e) => frames.push(JSON.parse(e.data));
  await waitFor(() => frames.some((f) => f.type === "session_state"), "session_state");
  return {
    frames,
    ws,
    send: (content) => ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID() })),
    // The way PPM's own `later` messages are sent (a spec approval, `send_project_turn`): no owner.
    later: (content) => ws.send(JSON.stringify({ type: "message", content, priority: "later", clientMessageId: crypto.randomUUID() })),
    // A headless turn the `rest` caller owns.
    rest: async (content, extra = {}) => {
      const r = await call(side, `/api/project/bgq/chat/sessions/${sess}/messages`, "POST", { content, priority: "later", ...extra });
      return r.status === 202 ? 202 : `${r.status} ${r.body?.error ?? JSON.stringify(r.body)}`;
    },
    dones: () => frames.filter((f) => f.type === "done").length,
  };
}

const outcome = {};
const gap = {};
const gap16 = {};
for (const side of ["ts", "rs"]) {
  const dir = `/scratch/proj-bgq-${side}`;
  mkdirSync(dir, { recursive: true });
  const created = await call(side, "/api/projects", "POST", { name: "bgq", path: dir });
  check(`${side}: create project`, created.status === 200 || created.status === 201, created);
  const tag = `lbg-${side}`;
  for (const f of ["bg-open", "bg-turn-release", "bg-release"]) rmSync(`/scratch/${f}-${tag}`, { force: true });

  const chat = await openChat(side, "later-bg");
  const { frames, later, rest, dones } = chat;
  chat.send(`fixture-bg:${tag}`);
  const o = (outcome[side] = {});

  // 1. `later` messages sent while the turn runs: they must not steer that turn. The REST one goes first: behind a
  //    person's `later` message TS refuses it (G14 below).
  o.turnOpen = await waitFor(() => existsSync(`/scratch/bg-open-${tag}`), "bg turn open");
  o.restMidAccepted = await rest("rest-mid");
  later("later-mid");
  await sleep(300);
  o.midWaitedForTurn = !texts(frames).includes("ok:later-mid") && !texts(frames).includes("ok:rest-mid");
  writeFileSync(`/scratch/bg-turn-release-${tag}`, "1");
  o.firstTurnDone = await waitFor(() => texts(frames).includes("bg-turn-done:"), "first turn done");

  // 2. The turn is over; its background task still runs. The queued messages go now, not when the task ends.
  o.restMidRanWhileTaskRuns = await waitFor(() => texts(frames).includes("ok:rest-mid"), "rest-mid ran", 8000);
  o.midRanWhileTaskRuns = await waitFor(() => texts(frames).includes("ok:later-mid"), "later-mid ran", 8000);

  // 3. `later` messages sent while only the background task runs go at once too.
  await waitFor(() => dones() >= 3, "queued turns done", 5000);
  later("later-after");
  o.afterRanWhileTaskRuns = await waitFor(() => texts(frames).includes("ok:later-after"), "later-after ran", 8000);
  await waitFor(() => dones() >= 4, "later-after done", 5000);
  o.restAfterAccepted = await rest("rest-after");
  o.restAfterRanWhileTaskRuns = await waitFor(() => texts(frames).includes("ok:rest-after"), "rest-after ran", 8000);
  o.followupBeforeTaskEnd = texts(frames).includes("bg-followup:");

  // 4. The task ends: its notification reaches this chat once, and the CLI's own follow-up turn runs once.
  await waitFor(() => dones() >= 5, "rest-after done", 5000);
  writeFileSync(`/scratch/bg-release-${tag}`, "1");
  o.followupRan = await waitFor(() => texts(frames).includes(`bg-followup:${tag}`), "followup", 10000);
  await sleep(1500);
  const all = texts(frames);
  o.followupCount = all.split(`bg-followup:${tag}`).length - 1;
  o.laterMidCount = all.split("ok:later-mid").length - 1;
  o.laterAfterCount = all.split("ok:later-after").length - 1;
  o.restMidCount = all.split("ok:rest-mid").length - 1;
  o.restAfterCount = all.split("ok:rest-after").length - 1;
  o.order = ["bg-turn-done:", "ok:rest-mid", "ok:later-mid", "ok:later-after", "ok:rest-after", "bg-followup:"].map((t) => all.indexOf(t)).every((i, n, a) => i >= 0 && (n === 0 || i > a[n - 1]));
  o.taskEndEvents = frames.filter((f) => f.type === "subagent_status" && f.toolUseId === `tu-bg-${tag}` && f.status === "completed").length;
  const lastQueue = frames.filter((f) => f.type === "queue_state").at(-1);
  o.queueEmpty = !lastQueue || lastQueue.queue.length === 0;
  chat.ws.close();

  // G14 (ppm/43): a REST message behind a running turn whose next turn a person's `later` message already holds.
  const gtag = `g14-${side}`;
  for (const f of ["bg-open", "bg-turn-release", "bg-release"]) rmSync(`/scratch/${f}-${gtag}`, { force: true });
  const g = await openChat(side, "g14");
  g.send(`fixture-bg:${gtag}`);
  await waitFor(() => existsSync(`/scratch/bg-open-${gtag}`), "g14 turn open");
  g.later("g14-person");
  gap[side] = await g.rest("g14-rest");
  writeFileSync(`/scratch/bg-turn-release-${gtag}`, "1");
  await waitFor(() => texts(g.frames).includes("ok:g14-person"), "g14 person ran", 8000);
  await waitFor(() => gap[side] !== 202 || texts(g.frames).includes("ok:g14-rest"), "g14 rest ran", 8000);
  // G16 (ppm/43): the turn is over, its background task runs, and a REST message asks for another effort than the
  // CLI was started with. TS refuses it (the CLI would have to restart, killing the task); Rust queues it.
  await waitFor(() => g.dones() >= 3, "g14 turns done", 5000);
  gap16[side] = await g.rest("g16-picks", { effort: "low" });
  writeFileSync(`/scratch/bg-release-${gtag}`, "1");
  await waitFor(() => texts(g.frames).includes(`bg-followup:${gtag}`), "g14 followup", 8000);
  g.ws.close();

  // A REST caller has places for 4 chats at once. A turn that has ended gives its place back even while its CLI
  // stays up for a background task: four such chats leave room for a fifth.
  const slots = [];
  for (let n = 0; n < 4; n++) {
    const stag = `slot${n}-${side}`;
    for (const f of ["bg-open", "bg-turn-release", "bg-release"]) rmSync(`/scratch/${f}-${stag}`, { force: true });
    const c = await openChat(side, `slot${n}`);
    c.tag = stag;
    c.accepted = await c.rest(`fixture-bg:${stag}`);
    await waitFor(() => existsSync(`/scratch/bg-open-${stag}`), "slot turn open");
    writeFileSync(`/scratch/bg-turn-release-${stag}`, "1");
    c.turnDone = await waitFor(() => texts(c.frames).includes("bg-turn-done:"), "slot turn done");
    slots.push(c);
  }
  const fifth = await openChat(side, "slot-fifth");
  o.fifthAccepted = await fifth.rest("slot-fifth");
  // The fixture answers `ok:` + the first 48 characters, which a REST turn's shared-context block fills.
  o.fifthRan = o.fifthAccepted === 202 && (await waitFor(() => fifth.dones() >= 1, "fifth ran", 8000));
  o.slotTurnsOpen = slots.map((c) => [c.accepted, c.turnDone]);
  for (const c of slots) writeFileSync(`/scratch/bg-release-${c.tag}`, "1");
  for (const c of slots) await waitFor(() => texts(c.frames).includes(`bg-followup:${c.tag}`), "slot followup", 8000);
  for (const c of [...slots, fifth]) c.ws.close();
}

for (const side of ["ts", "rs"]) {
  const o = outcome[side];
  check(`${side}: later waits for the running turn`, o.turnOpen && o.midWaitedForTurn && o.firstTurnDone, o);
  check(`${side}: queued later runs once the turn ends, while the background task still runs`, o.midRanWhileTaskRuns && o.laterMidCount === 1, o);
  check(`${side}: later sent while only the background task runs goes at once`, o.afterRanWhileTaskRuns && !o.followupBeforeTaskEnd && o.laterAfterCount === 1, o);
  check(`${side}: a REST later message waits for the turn, then goes while the background task runs`,
    o.restMidAccepted === 202 && o.restAfterAccepted === 202 && o.restMidRanWhileTaskRuns && o.restAfterRanWhileTaskRuns && o.restMidCount === 1 && o.restAfterCount === 1, o);
  check(`${side}: the task's end reaches the chat once, after the queued messages`, o.followupRan && o.followupCount === 1 && o.order && o.queueEmpty, o);
  check(`${side}: a REST turn that ended gives its place back while its background task runs`,
    o.slotTurnsOpen.every(([a, d]) => a === 202 && d) && o.fifthAccepted === 202 && o.fifthRan, o);
}
check("ts and rs agree", JSON.stringify(outcome.ts) === JSON.stringify(outcome.rs), outcome.ts, outcome.rs);

// Known gap G14 / ppm/43, kept out of the comparison until ppm/43 lands: then require gap.rs === gap.ts.
check("ts: a REST message behind a turn already queued for a person is refused (BUSY_QUEUED)", gap.ts === "409 BUSY_QUEUED", gap.ts);
console.log(`KNOWN GAP G14 / ppm/43: REST behind a person's queued turn — ts=${JSON.stringify(gap.ts)} rs=${JSON.stringify(gap.rs)}${gap.rs === gap.ts ? " (now agrees: drop this mark)" : ""}`);
console.log(`KNOWN GAP G16 / ppm/43: REST with its own picks while a background task runs — ts=${JSON.stringify(gap16.ts)} rs=${JSON.stringify(gap16.rs)}${gap16.rs === gap16.ts ? " (now agrees: drop this mark)" : ""}`);
finish("p8-later-background");
