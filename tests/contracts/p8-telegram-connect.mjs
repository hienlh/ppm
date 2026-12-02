// Paired contract for the shared per-bot Telegram connect poller: Notifications + Assistant sharing
// one bot (bridge off, bridge on, bridge stop/start handoff) and separate bots, verified against a
// 409-enforcing fake Telegram Bot API peer (tests/e2e/fixtures/telegram-connect-peer.ts).
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { readFileSync } from "node:fs";

const peers = JSON.parse(readFileSync("/scratch/peers.json", "utf8"));
const BOT_A = "123456789:" + "A".repeat(35);
const BOT_B = "987654321:" + "B".repeat(35);

const servers = [
  ["ts", Number(process.env.PPM_REF_PORT), process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rust", Number(process.env.PPM_RS_PORT), process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];

const norm = (value) =>
  JSON.parse(
    JSON.stringify(value)
      .replace(/"(created_at|approved_at|expiresAt)":\d+/g, '"$1":"T"')
      .replace(/start=[A-Za-z0-9_-]{16,}/g, "start=TOKEN"),
  );
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(check, what, ms = 12000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await check()) return;
    await sleep(50);
  }
  throw Error("timed out waiting for " + what);
}

async function scenario(label, port, token, peer) {
  const log = [];
  const base = "http://127.0.0.1:" + port;
  const api = "http://127.0.0.1:" + peer.telegram;
  const headers = { Authorization: "Bearer " + token, "Content-Type": "application/json" };
  const call = async (method, path, body) => {
    const res = await fetch(base + path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    let json = null;
    try {
      json = await res.json();
    } catch {}
    return [res.status, json];
  };
  const rec = (name, value) => log.push([name, norm(value)]);
  const requests = async () => await (await fetch(api + "/__requests")).json();
  const sends = async () => (await requests()).filter((r) => r.method === "sendMessage");
  const stats = async () => await (await fetch(api + "/__stats")).json();
  const push = (message) => fetch(api + "/__push", { method: "POST", body: JSON.stringify(message) }).then((r) => r.json());

  let seenSends = 0;
  const nextSend = async (what) => {
    await waitFor(async () => (await sends()).length >= seenSends + 1, what);
    const all = await sends();
    const got = all.slice(seenSends);
    seenSends = all.length;
    return got.map((m) => [m.botId, m.body.chat_id, m.body.text]);
  };
  const startLink = async (path) => {
    const [status, res] = await call("POST", path);
    assert.equal(status, 200, path + " -> " + JSON.stringify(res));
    return /start=([A-Za-z0-9_-]+)/.exec(res.data.url)[1];
  };

  // Configure BOTH Notifications and Assistant with the SAME shared bot BOT_A (bridge stays OFF).
  assert.equal((await call("PUT", "/api/settings/telegram", { bot_token: BOT_A }))[0], 200);
  assert.equal((await call("PUT", "/api/settings/clawbot/telegram", { bot_token: BOT_A }))[0], 200);
  rec("shared status notify", await call("GET", "/api/notifications/telegram"));
  rec("shared status assistant", await call("GET", "/api/settings/clawbot/telegram"));

  // 1. Both connect links open at once on shared BOT_A with bridge OFF -> ONE poller, zero 409s.
  const notifyTok1 = await startLink("/api/notifications/telegram/connect");
  const assistTok1 = await startLink("/api/settings/clawbot/telegram/connect");
  await waitFor(async () => (await requests()).some((r) => r.method === "getUpdates" && r.botId === "123456789"), "shared poller active");
  await sleep(350);
  const s1 = await stats();
  assert.deepEqual(s1.conflictsByBot, {}, label + " had 409 with both links open: " + JSON.stringify(s1));
  assert.equal(s1.maxConcurrentByBot["123456789"], 1, label + " concurrency > 1: " + JSON.stringify(s1));

  // Bad token on shared bot replies naming "Settings".
  await push({ botId: "123456789", chat: { id: 7, type: "private" }, from: { id: 7, first_name: "Ann", username: "ann" }, text: "/start AAAAAAAAAAAAAAAAAAAAAAAA" });
  rec("shared bad token", await nextSend("bad token reply"));

  // Assistant link in a group is refused and left usable.
  await push({ botId: "123456789", chat: { id: -100, type: "group" }, from: { id: 7, first_name: "Ann", username: "ann" }, text: "/start " + assistTok1 });
  rec("shared assistant group refused", await nextSend("assistant group refusal"));

  // Assistant link in private chat connects Assistant; Notifications link remains open on the same poller.
  await push({ botId: "123456789", chat: { id: 7, type: "private" }, from: { id: 7, first_name: "Ann", username: "ann" }, text: "/start " + assistTok1 });
  rec("shared assistant connected", await nextSend("assistant connected"));
  await waitFor(async () => (await call("GET", "/api/settings/clawbot/telegram"))[1].data.connect.active === false, "assistant link spent");
  rec("notify link still active", (await call("GET", "/api/notifications/telegram"))[1].data.connect.active);

  // Notifications link in group chat connects Notifications; poller confirms offset and stops.
  await push({ botId: "123456789", chat: { id: -100, type: "group" }, from: { id: 7, first_name: "Ann", username: "ann" }, text: "/start " + notifyTok1 });
  rec("shared notify connected", await nextSend("notify connected"));
  await waitFor(async () => (await call("GET", "/api/notifications/telegram"))[1].data.connect.active === false, "notify link spent");
  await waitFor(async () => (await requests()).some((r) => r.method === "getUpdates" && r.timeout === 0 && r.botId === "123456789"), "shared poller confirmed offset");
  rec("notify chats after shared off", (await call("GET", "/api/notifications/telegram"))[1].data.chats);
  rec("assistant chats after shared off", (await call("GET", "/api/settings/clawbot/telegram"))[1].data.chats);

  // 2. Turn bridge ON on shared BOT_A, then open Notifications connect link -> bridge reads it, zero 409s.
  assert.equal((await call("PUT", "/api/settings/clawbot", { enabled: true }))[0], 200);
  await waitFor(async () => (await call("GET", "/api/assistant/telegram"))[1].data.running === true, "bridge running");
  const notifyTok2 = await startLink("/api/notifications/telegram/connect");
  await sleep(350);
  const s2 = await stats();
  assert.deepEqual(s2.conflictsByBot, {}, label + " had 409 with bridge ON + notify link: " + JSON.stringify(s2));
  const pushed2 = await push({ botId: "123456789", chat: { id: -200, type: "group" }, from: { id: 8, first_name: "Bob" }, text: "/start " + notifyTok2 });
  rec("notify connected via bridge", await nextSend("notify via bridge"));
  await waitFor(async () => (await call("GET", "/api/notifications/telegram"))[1].data.chats.length === 2, "second notify chat");
  rec("notify chats via bridge", (await call("GET", "/api/notifications/telegram"))[1].data.chats);
  // Wait for the bridge's next getUpdates poll to confirm pushed2's update_id before stopping the bridge,
  // matching normal steady-state handoff (the bridge confirms delivered updates on its next poll).
  await waitFor(
    async () => (await requests()).some((r) => r.method === "getUpdates" && r.botId === "123456789" && r.offset > pushed2.update_id),
    "bridge confirmed pushed2 offset",
  );

  // 3. Open Notifications link while bridge is ON, then stop bridge -> shared connect poller takes over!
  const notifyTok3 = await startLink("/api/notifications/telegram/connect");
  assert.equal((await call("PUT", "/api/settings/clawbot", { enabled: false }))[0], 200);
  await waitFor(async () => (await call("GET", "/api/assistant/telegram"))[1].data.running === false, "bridge stopped");
  const pushed3 = await push({ botId: "123456789", chat: { id: 33, type: "private" }, from: { id: 33, first_name: "Cara" }, text: "/start " + notifyTok3 });
  rec("notify connected after bridge stop", await nextSend("notify after bridge stop"));
  await waitFor(async () => (await call("GET", "/api/notifications/telegram"))[1].data.chats.length === 3, "third notify chat");
  await waitFor(
    async () => (await requests()).some((r) => r.method === "getUpdates" && r.botId === "123456789" && r.offset > pushed3.update_id),
    "connect poller confirmed pushed3 offset",
  );

  // 4. Open Notifications link with bridge OFF (poller running), then start bridge -> clean handoff, zero 409s!
  const notifyTok4 = await startLink("/api/notifications/telegram/connect");
  const pollsBefore = (await requests()).filter((r) => r.method === "getUpdates" && r.botId === "123456789").length;
  await waitFor(async () => (await requests()).filter((r) => r.method === "getUpdates" && r.botId === "123456789").length > pollsBefore, "connect poller active before handoff");
  assert.equal((await call("PUT", "/api/settings/clawbot", { enabled: true }))[0], 200);
  await waitFor(async () => (await call("GET", "/api/assistant/telegram"))[1].data.running === true, "bridge running after handoff");
  const pushed4 = await push({ botId: "123456789", chat: { id: -400, type: "group" }, from: { id: 40, first_name: "Dan" }, text: "/start " + notifyTok4 });
  rec("notify connected after bridge handoff", await nextSend("notify after handoff"));
  await waitFor(async () => (await call("GET", "/api/notifications/telegram"))[1].data.chats.length === 4, "fourth notify chat");
  await waitFor(
    async () => (await requests()).some((r) => r.method === "getUpdates" && r.botId === "123456789" && r.offset > pushed4.update_id),
    "bridge confirmed pushed4 offset",
  );

  // 5. Separate bots: switch Notifications to BOT_B while bridge keeps reading BOT_A -> both work, zero 409s.
  assert.equal((await call("PUT", "/api/settings/telegram", { bot_token: BOT_B }))[0], 200);
  rec("separate bot status", (await call("GET", "/api/notifications/telegram"))[1].data.sharedWithPPMBot);
  const notifyTok5 = await startLink("/api/notifications/telegram/connect");
  await push({ botId: "987654321", chat: { id: 55, type: "private" }, from: { id: 55, first_name: "Eve" }, text: "/start " + notifyTok5 });
  rec("separate bot notify connected", await nextSend("separate bot notify"));
  await waitFor(async () => (await call("GET", "/api/notifications/telegram"))[1].data.chats.length === 5, "fifth notify chat");
  rec("final notify chats", (await call("GET", "/api/notifications/telegram"))[1].data.chats);

  // Stop bridge cleanly before finishing.
  assert.equal((await call("PUT", "/api/settings/clawbot", { enabled: false }))[0], 200);
  await waitFor(async () => (await call("GET", "/api/assistant/telegram"))[1].data.running === false, "bridge stopped cleanly");

  const finalStats = await stats();
  assert.deepEqual(finalStats.conflictsByBot, {}, label + " had 409 conflicts: " + JSON.stringify(finalStats));
  assert.ok((finalStats.maxConcurrentByBot["123456789"] ?? 0) <= 1, label + " bot A concurrency > 1: " + JSON.stringify(finalStats));
  assert.ok((finalStats.maxConcurrentByBot["987654321"] ?? 0) <= 1, label + " bot B concurrency > 1: " + JSON.stringify(finalStats));
  return log;
}

const logs = [];
for (const [label, port, home, file, query] of servers) {
  const db = new Database(home + "/" + file, { readonly: true });
  const { token } = db.query(query).get();
  db.close();
  logs.push(await scenario(label, port, token, peers[label]));
}
const [reference, rust] = logs;
assert.equal(rust.length, reference.length);
for (let i = 0; i < reference.length; i++) {
  assert.deepEqual(rust[i], reference[i], "step " + reference[i][0]);
}
console.log("PASS Telegram shared connect poller", rust.length, "steps (0 409 conflicts on both servers)");
