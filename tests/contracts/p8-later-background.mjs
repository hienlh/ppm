// ppm/40, paired TS-vs-Rust: a `later` message (a spec approval) waits for the running
// turn to end, and only for that. A Claude turn can end while one of its background tasks (`run_in_background`)
// still runs; the CLI is idle then and TS's `later` push runs at once. Rust held the message in its own queue
// until the background task ended (socket.rs `if !live_tasks.is_empty(){continue;}`), so a chat showed
// "1 queued · sent when the AI is ready" for as long as the task ran.
// Also checked: the task's end still reaches the same chat once, after the queued messages ran.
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

const outcome = {};
for (const side of ["ts", "rs"]) {
  const dir = `/scratch/proj-bgq-${side}`;
  mkdirSync(dir, { recursive: true });
  const created = await call(side, "/api/projects", "POST", { name: "bgq", path: dir });
  check(`${side}: create project`, created.status === 200 || created.status === 201, created);
  const sess = (await call(side, "/api/project/bgq/chat/sessions", "POST", { providerId: "claude", title: "later-bg" })).body.data.id;
  const tag = `lbg-${side}`;
  for (const f of ["bg-open", "bg-turn-release", "bg-release"]) rmSync(`/scratch/${f}-${tag}`, { force: true });

  const frames = [];
  const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/project/bgq/chat/${sess}?providerId=claude&token=${encodeURIComponent(tokens[side])}`);
  ws.onmessage = (e) => frames.push(JSON.parse(e.data));
  await waitFor(() => frames.some((f) => f.type === "session_state"), "session_state");
  ws.send(JSON.stringify({ type: "message", content: `fixture-bg:${tag}`, clientMessageId: crypto.randomUUID() }));

  const o = (outcome[side] = {});
  // Sent the way PPM's own `later` messages are (a spec approval, `send_project_turn`): no extension owner. A REST
  // `/messages` send is an extension-owned headless message, which never joins another owner's CLI.
  const later = (content) => ws.send(JSON.stringify({ type: "message", content, priority: "later", clientMessageId: crypto.randomUUID() }));
  // 1. A `later` message sent while the turn runs: it must not steer that turn.
  o.turnOpen = await waitFor(() => existsSync(`/scratch/bg-open-${tag}`), "bg turn open");
  later("later-mid");
  await sleep(300);
  o.midWaitedForTurn = !texts(frames).includes("ok:later-mid");
  writeFileSync(`/scratch/bg-turn-release-${tag}`, "1");
  o.firstTurnDone = await waitFor(() => texts(frames).includes("bg-turn-done:"), "first turn done");

  // 2. The turn is over; its background task still runs. The queued message goes now, not when the task ends.
  o.midRanWhileTaskRuns = await waitFor(() => texts(frames).includes("ok:later-mid"), "later-mid ran", 8000);

  // 3. A `later` message sent while only the background task runs goes at once too.
  await waitFor(() => frames.filter((f) => f.type === "done").length >= 2, "later-mid done", 5000);
  later("later-after");
  o.afterRanWhileTaskRuns = await waitFor(() => texts(frames).includes("ok:later-after"), "later-after ran", 8000);
  o.followupBeforeTaskEnd = texts(frames).includes("bg-followup:");

  // 4. The task ends: its notification reaches this chat once, and the CLI's own follow-up turn runs once.
  await waitFor(() => frames.filter((f) => f.type === "done").length >= 3, "later-after done", 5000);
  writeFileSync(`/scratch/bg-release-${tag}`, "1");
  o.followupRan = await waitFor(() => texts(frames).includes(`bg-followup:${tag}`), "followup", 10000);
  await sleep(1500);
  const all = texts(frames);
  o.followupCount = all.split(`bg-followup:${tag}`).length - 1;
  o.laterMidCount = all.split("ok:later-mid").length - 1;
  o.laterAfterCount = all.split("ok:later-after").length - 1;
  o.order = ["bg-turn-done:", "ok:later-mid", "ok:later-after", "bg-followup:"].map((t) => all.indexOf(t)).every((i, n, a) => i >= 0 && (n === 0 || i > a[n - 1]));
  o.taskEndEvents = frames.filter((f) => f.type === "subagent_status" && f.toolUseId === `tu-bg-${tag}` && f.status === "completed").length;
  const lastQueue = frames.filter((f) => f.type === "queue_state").at(-1);
  o.queueEmpty = !lastQueue || lastQueue.queue.length === 0;
  ws.close();
}

for (const side of ["ts", "rs"]) {
  const o = outcome[side];
  check(`${side}: later waits for the running turn`, o.turnOpen && o.midWaitedForTurn && o.firstTurnDone, o);
  check(`${side}: queued later runs once the turn ends, while the background task still runs`, o.midRanWhileTaskRuns && o.laterMidCount === 1, o);
  check(`${side}: later sent while only the background task runs goes at once`, o.afterRanWhileTaskRuns && !o.followupBeforeTaskEnd && o.laterAfterCount === 1, o);
  check(`${side}: the task's end reaches the chat once, after the queued messages`, o.followupRan && o.followupCount === 1 && o.order && o.queueEmpty, o);
}
check("ts and rs agree", JSON.stringify(outcome.ts) === JSON.stringify(outcome.rs), outcome.ts, outcome.rs);
finish("p8-later-background");
