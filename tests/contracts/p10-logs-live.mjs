// Paired fixture: the Logs window's live tail over `/ws/global`. A socket sends `logs:subscribe`, and once a second gets what was
// appended to ppm.log since (never what was there before), as one `logs:lines` event; `logs:unsubscribe` stops it.
import { appendFileSync, chmodSync, writeFileSync } from "node:fs";
import { HOMES, call, check, compare, finish, globalEvents } from "/contracts/basic-lib.mjs";

const iso = (ms) => new Date(ms).toISOString();
const NOW = Date.now();
const line = (n, lv, tag, msg) => `[${iso(NOW - 60_000 + n * 1000)}] [${lv}] [${tag}] ${msg}\n`;
const append = (text) => {
  for (const side of ["ts", "rs"]) {
    const file = `${HOMES[side]}/ppm.log`;
    chmodSync(file, 0o644);
    appendFileSync(file, text);
    chmodSync(file, 0o444);
  }
};

if (process.env.MINIMAL === "1") {
  for (const side of ["ts", "rs"]) {
    const info = await call(side, "/api/info", "GET", undefined, { login: false });
    check(`minimal_mode is true on ${side}`, info.status === 200 && info.body.data?.minimal_mode === true, info);
  }
  await compare("minimal mode refuses /api/logs", "/api/logs");
  const events = await globalEvents();
  const mine = (side) => events.out[side].filter((e) => e.type === "logs:lines");
  events.send({ type: "logs:subscribe" });
  await Bun.sleep(300);
  append(line(10, "ERROR", "chat", "live-minimal-ignored"));
  await Bun.sleep(2500);
  check("minimal mode ignores logs:subscribe and pushes no logs:lines", mine("ts").length === 0 && mine("rs").length === 0, { ts: mine("ts"), rs: mine("rs") });
  events.close();
  finish("p10-logs-live (minimal)");
  process.exit(0);
}

for (const side of ["ts", "rs"]) {
  const file = `${HOMES[side]}/ppm.log`;
  writeFileSync(file, line(0, "INFO", "supervisor", "live-before one") + line(1, "WARN", "sdk", "live-before two"));
  chmodSync(file, 0o444); // the reference server writes its own request lines into a log it can write to
}

const events = await globalEvents();
const mine = (side) => events.out[side].filter((e) => e.type === "logs:lines").flatMap((e) => e.entries).filter((e) => e.msg.startsWith("live-"));
const waitFor = async (n) => {
  for (let i = 0; i < 80; i++) { if (["ts", "rs"].every((s) => mine(s).length >= n)) return true; await Bun.sleep(100); }
  return false;
};
const shape = (side) => mine(side).map((e) => ({ lv: e.lv, src: e.src, tag: e.tag, msg: e.msg, more: e.more ?? null, sid: e.sid ?? null }));
const same = (label) => { const [a, b] = [shape("ts"), shape("rs")]; check(label, JSON.stringify(a) === JSON.stringify(b) && a.length > 0, { ts: a, rs: b }); };

// Nothing is pushed before a subscription.
append(line(2, "ERROR", "chat", "live-unsubscribed"));
await Bun.sleep(1500);
check("no lines before logs:subscribe", mine("ts").length === 0 && mine("rs").length === 0, { ts: mine("ts"), rs: mine("rs") });

// After it: only what comes after, including a continuation line.
events.send({ type: "logs:subscribe" });
await Bun.sleep(300);
append(line(3, "ERROR", "chat", "live-after one") + "  detail of one\n" + line(4, "WARN", "git", "live-after two"));
check("the appended lines are pushed", await waitFor(2), { ts: mine("ts").length, rs: mine("rs").length });
same("both push the same records");
check("the old lines are not pushed", ![...mine("ts"), ...mine("rs")].some((e) => e.msg.startsWith("live-before") || e.msg === "live-unsubscribed"), {});
{
  const e = events.out.rs.filter((x) => x.type === "logs:lines")[0];
  check("the event carries titles", e && typeof e.titles === "object" && e.titles !== null, e);
}

// A second subscribe changes nothing; a later append arrives once.
events.send({ type: "logs:subscribe" });
const before = mine("rs").length;
append(line(5, "ERROR", "chat", "live-after three"));
check("a later append arrives", await waitFor(before + 1), { ts: mine("ts").length, rs: mine("rs").length });
await Bun.sleep(1500);
check("and only once", mine("ts").length === before + 1 && mine("rs").length === before + 1, { ts: mine("ts").length, rs: mine("rs").length });
same("still the same records");

// Unsubscribe stops it.
events.send({ type: "logs:unsubscribe" });
await Bun.sleep(300);
const stopped = mine("rs").length;
append(line(6, "ERROR", "chat", "live-after unsubscribe"));
await Bun.sleep(2500);
check("nothing after logs:unsubscribe", mine("ts").length === stopped && mine("rs").length === stopped, { ts: mine("ts").length, rs: mine("rs").length });

events.close();
finish("p10-logs-live");
