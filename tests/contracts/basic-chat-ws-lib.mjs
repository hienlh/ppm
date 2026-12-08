// Shared by basic-chat-ws-fields.mjs and basic-chat-ws-answers.mjs (ppm/73): a chat socket per side, the comparison of
// two sides with per-side ids and folders masked, and the known deviations those suites carry.
import { PORTS, tokens, call, check, finish as libFinish } from "/contracts/basic-lib.mjs";

export const SIDES = ["ts", "rs"];
/** Text replaced on one side before comparing: `[from, to]` pairs, added by each suite. */
export const masks = { ts: [], rs: [] };
/** Per-side ids named in what is compared: `named.LABEL = { ts, rs }`. */
export const named = {};
// Keys whose value is a time, a counter or a per-run id, never a field's effect.
const VOLATILE = new Set(["serverTime", "timestamp", "startedAt", "endedAt", "receivedAt", "durationMs", "duration_ms", "duration_api_ms", "total_cost_usd", "costUsd", "usage", "streamSeq", "seq", "uuid", "sdkUuid", "id", "clientMessageId", "optimisticId", "requestId", "turnId", "promptId", "toolUseId", "tool_use_id", "createdAt", "updatedAt", "elapsedMs", "ms", "at", "messageReceivedAt", "queuedAt", "expiresAt", "deadline"]);
// The chips' display data is base64 of JSON naming per-side ids; decoded so the masks reach them.
const decodeDisplay = (text) => text.replace(/(Display data[^:\n]*: )([A-Za-z0-9+/]+={0,2})/g, (_, head, b64) => head + "<decoded " + Buffer.from(b64, "base64").toString("utf8") + ">");
export const view = (side, value) => {
  let text = JSON.stringify(JSON.parse(JSON.stringify(value ?? null), (_k, v) => (typeof v === "string" ? decodeDisplay(v) : v)));
  for (const [from, to] of masks[side]) text = text.split(from).join(to);
  for (const [label, ids] of Object.entries(named)) text = text.split(ids[side]).join(label);
  const strip = (v) => (Array.isArray(v) ? v.map(strip) : v && typeof v === "object" ? Object.fromEntries(Object.entries(v).filter(([k]) => !VOLATILE.has(k)).map(([k, x]) => [k, strip(x)])) : v);
  return strip(JSON.parse(text));
};

/**
 * Deviations of ppm-rs these suites found and report (ppm/73), by the exact label of the check that shows them. Such a
 * check prints KNOWN instead of failing, so the gate stays green while the fix is a ticket of its own; once ppm-rs
 * matches, the suite fails until the entry is removed. A label is matched whole, never as a prefix, so one entry
 * cannot hide another check of the same case; and the checks that a turn ended or a card came (`check`, not
 * `verdict`) can never be KNOWN: an entry naming one fails as never run, so a ppm-rs that hangs or crashes is red.
 */
export const KNOWN = {};
const knownSeen = new Map();
const knownFor = (label) => (Object.hasOwn(KNOWN, label) ? label : undefined);
export const verdict = (label, ok, detail) => {
  const known = knownFor(label);
  if (known) {
    knownSeen.set(known, (knownSeen.get(known) ?? false) || !ok);
    if (!ok) { console.log("KNOWN " + label + " — " + KNOWN[known]); return; }
  }
  check(label, ok, detail);
};
const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
/** Where two values first differ, both values there in full (basic-lib cuts what it prints at 600 characters). */
const where = (a, b, path = "") => {
  if (a && b && typeof a === "object" && typeof b === "object") {
    for (const k of new Set([...Object.keys(a), ...Object.keys(b)])) { const d = where(a[k], b[k], path + "/" + k); if (d) return d; }
    return null;
  }
  return JSON.stringify(a) === JSON.stringify(b) ? null : { path, ts: a, rs: b };
};
export const same = (label, a, b) => {
  const equal = JSON.stringify(canon(a)) === JSON.stringify(canon(b));
  if (!equal) console.log("DIFF " + label + " " + JSON.stringify(where(canon(a), canon(b))).slice(0, 6000));
  verdict(label, equal, { ts: canon(a), rs: canon(b) });
};
export const finish = (name) => {
  for (const key of Object.keys(KNOWN)) {
    if (!knownSeen.has(key)) check("KNOWN entry ran: " + key, false, "no check carries this label");
    else if (!knownSeen.get(key)) check("KNOWN entry still differs: " + key + " (ppm-rs matches now: remove it from KNOWN)", false, KNOWN[key]);
  }
  libFinish(name);
};

/** The fake Anthropic API's control port (start-chat-fixture.ts). */
export const fixture = async (path, body) => (await fetch("http://127.0.0.1:8295" + path, body ? { method: "POST", body: JSON.stringify(body) } : undefined)).json();
export const idle = async (label) => {
  for (let i = 0; i < 160; i++) {
    const [a, b] = [await call("ts", "/api/chat/sessions/running"), await call("rs", "/api/chat/sessions/running")];
    if (!a.body.data?.length && !b.body.data?.length) return;
    await Bun.sleep(250);
  }
  check("everything finished: " + label, false, null);
};
export const make = async (label, project, title) => {
  const ids = {};
  for (const side of SIDES) ids[side] = (await call(side, "/api/project/" + project + "/chat/sessions", "POST", { providerId: "claude", title })).body.data.id;
  named[label] = ids;
  return ids;
};

/** A chat socket of one side: every frame it got, `send`, and `until(pred, timeout, from)`. */
export const open = (side, project, id) => new Promise((resolve, reject) => {
  const frames = [];
  const waiters = [];
  const ws = new WebSocket("ws://127.0.0.1:" + PORTS[side] + "/ws/project/" + project + "/chat/" + id + "?providerId=claude&token=" + encodeURIComponent(tokens[side]));
  const sock = {
    frames,
    send: (frame) => ws.send(JSON.stringify(frame)),
    until: (pred, timeout = 40000, from = 0) => new Promise((res) => {
      const hit = () => frames.slice(from).find(pred);
      if (hit()) return res(hit());
      const t = setTimeout(() => res(null), timeout);
      waiters.push(() => { const f = hit(); if (f) { clearTimeout(t); res(f); return true; } return false; });
    }),
    close: () => ws.close(),
  };
  ws.onmessage = (e) => {
    frames.push(JSON.parse(e.data));
    for (let i = waiters.length - 1; i >= 0; i--) if (waiters[i]()) waiters.splice(i, 1);
    if (frames.length === 1) resolve(sock);
  };
  ws.onerror = () => reject(Error("socket error " + side));
});
