// Shared by the basic-* suites: one request, sent in lockstep to the pinned TypeScript server and to ppm-rs.
// Runs only inside the scratch namespace (run-p1.sh). Nothing here knows a real home, token or listener.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { createHash } from "node:crypto";
import { join } from "node:path";

export const PORTS = { ts: Number(process.env.PPM_REF_PORT), rs: Number(process.env.PPM_RS_PORT) };
const listeners = {
  ts: [process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  rs: [process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
};
export const HOMES = { ts: process.env.PPM_HOME, rs: process.env.PPM_RS_HOME };
export const tokens = {};
for (const [side, [home, file, query]] of Object.entries(listeners)) {
  assert(home?.startsWith("/scratch/"), "run in the scratch namespace");
  const db = new Database(join(home, file), { readonly: true });
  tokens[side] = db.query(query).get().token;
  db.close();
}

/** One call. `body` may be a value (sent as JSON), a FormData, or { raw, type } for exact bytes. */
export async function call(side, path, method = "GET", body, { login = true, headers = {}, binary = false } = {}) {
  const h = { ...headers };
  let payload;
  if (body instanceof FormData) payload = body;
  else if (body && typeof body === "object" && "raw" in body) { payload = body.raw; if (body.type) h["Content-Type"] = body.type; }
  else if (body !== undefined) { payload = JSON.stringify(body); h["Content-Type"] = "application/json"; }
  if (login) h.Authorization = "Bearer " + tokens[side];
  const r = await fetch("http://127.0.0.1:" + PORTS[side] + path, { method, headers: h, body: payload, redirect: "manual" });
  const type = r.headers.get("content-type") ?? "";
  const buf = Buffer.from(await r.arrayBuffer());
  let parsed;
  if (binary || !/json|text|xml/.test(type)) parsed = { sha256: createHash("sha256").update(buf).digest("hex"), bytes: buf.length };
  else if (type.includes("json")) { try { parsed = JSON.parse(buf.toString()); } catch { parsed = buf.toString(); } }
  else parsed = buf.toString();
  return { status: r.status, type: type.split(";")[0], headers: Object.fromEntries(r.headers), body: parsed };
}

export const failures = [];
export const record = [];
const ok = (m) => { console.log("PASS", m); record.push(["PASS", m]); };
/** The first place two values differ, as a path with both sides' value there. */
const firstDiff = (a, b, path = "") => {
  if (a && b && typeof a === "object" && typeof b === "object") {
    for (const k of new Set([...Object.keys(a), ...Object.keys(b)])) { const d = firstDiff(a[k], b[k], path + "/" + k); if (d) return d; }
    return null;
  }
  if (JSON.stringify(a) === JSON.stringify(b)) return null;
  return path + " ts=" + JSON.stringify(a)?.slice(0, 160) + " rs=" + JSON.stringify(b)?.slice(0, 160);
};
const fail = (m, a, b) => { failures.push(m); record.push(["FAIL", m]); console.log("FAIL", m, "\n  ts:", JSON.stringify(a)?.slice(0, 600), "\n  rs:", JSON.stringify(b)?.slice(0, 600), "\n  first difference:", firstDiff(a, b)); };

/** Text that differs by side only because each server was given its own folder; replaced by @P before comparing. */
export const masks = { ts: [], rs: [] };
export const maskPaths = (ts, rs) => { masks.ts.push(ts); masks.rs.push(rs); };
const viewOf = (normalize, keep, side) => (r) => {
  let view = { status: r.status, type: r.type, body: r.body, ...Object.fromEntries(keep.map((k) => [k, r.headers[k]])) };
  if (masks[side].length) { let text = JSON.stringify(view); for (const m of masks[side]) text = text.split(m).join("@P"); view = JSON.parse(text); }
  return normalize(withoutBlockMarks(view));
};

/** ppm/319: ppm-rs marks a Claude thinking block (`end`, `narration`, `ms`) for its "Claude Code" look; the reference sends none. */
const withoutBlockMarks = (view) => JSON.parse(JSON.stringify(view), (_, v) => {
  if (v?.type !== "thinking" || v.end !== true) return v;
  const { end, narration, ms, ...rest } = v;
  return rest;
});

/** A model list in any order: ppm-rs orders Claude's by family. */
export const byModel = (r) => (Array.isArray(r.body?.data) ? { ...r, body: { ...r.body, data: [...r.body.data].sort((a, b) => String(a.value).localeCompare(String(b.value))) } } : r);

/** Same request to both; the normalised {status, type, body} (plus chosen headers) must be equal. */
export async function compare(label, path, method = "GET", body, opts = {}) {
  const { normalize = (x) => x, headers: keep = [], expectStatus, ...rest } = opts;
  const [a, b] = [await call("ts", path, method, body, rest), await call("rs", path, method, body, rest)];
  const [va, vb] = [viewOf(normalize, keep, "ts")(a), viewOf(normalize, keep, "rs")(b)];
  try {
    assert.deepEqual(vb, va);
    if (expectStatus !== undefined) assert.equal(a.status, expectStatus, "reference status");
    ok(method + " " + path + " " + label + " -> " + a.status);
  } catch (e) { fail(method + " " + path + " " + label, va, vb); }
  return [a, b];
}

/** Per-side request (the bodies differ by side, e.g. a clone target). Compares the normalised result. */
export async function compareSides(label, path, method, bodies, opts = {}) {
  const { normalize = (x) => x, headers: keep = [], ...rest } = opts;
  const [a, b] = [await call("ts", path, method, bodies.ts, rest), await call("rs", path, method, bodies.rs, rest)];
  const [va, vb] = [viewOf(normalize, keep, "ts")(a), viewOf(normalize, keep, "rs")(b)];
  try { assert.deepEqual(vb, va); ok(method + " " + path + " " + label + " -> " + a.status); } catch { fail(method + " " + path + " " + label, va, vb); }
  return [a, b];
}

/** Per-side paths (a query that names a file in each side's own folder). Compares the normalised result. */
export async function comparePaths(label, paths, method = "GET", body, opts = {}) {
  const { normalize = (x) => x, headers: keep = [], ...rest } = opts;
  const [a, b] = [await call("ts", paths.ts, method, body, rest), await call("rs", paths.rs, method, body, rest)];
  const [va, vb] = [viewOf(normalize, keep, "ts")(a), viewOf(normalize, keep, "rs")(b)];
  try { assert.deepEqual(vb, va); ok(method + " " + paths.ts.split("?")[0] + " " + label + " -> " + a.status); } catch { fail(method + " " + paths.ts + " " + label, va, vb); }
  return [a, b];
}

/** Per-side ids: `mk(id)` builds the path for each side; ids are masked as ID in what is compared. */
export async function compareIds(label, ids, mk, method = "GET", body, opts = {}) {
  const { normalize = (x) => x, headers: keep = [], expectStatus, ...rest } = opts;
  const mask = (side) => (r) => {
    let text = JSON.stringify({ status: r.status, type: r.type, body: r.body, ...Object.fromEntries(keep.map((k) => [k, r.headers[k]])) });
    for (const m of masks[side]) text = text.split(m).join("@P");
    return normalize(JSON.parse(text.split(ids[side]).join("ID")));
  };
  const bodyFor = (side) => (typeof body === "function" ? body(ids[side], side) : body);
  const [a, b] = [await call("ts", mk(ids.ts), method, bodyFor("ts"), rest), await call("rs", mk(ids.rs), method, bodyFor("rs"), rest)];
  const [va, vb] = [mask("ts")(a), mask("rs")(b)];
  try {
    assert.deepEqual(vb, va);
    // With `expectStatus` both sides must also answer exactly that, so two equal wrong answers (404s, 500s) cannot pass.
    if (expectStatus !== undefined) { assert.equal(a.status, expectStatus, "reference status"); assert.equal(b.status, expectStatus, "ppm-rs status"); }
    ok(method + " " + mk("ID") + " " + label + " -> " + a.status);
  } catch { fail(method + " " + mk("ID") + " " + label, va, vb); }
  return [a, b];
}

/** One chat turn over the project chat socket; resolves with the frames up to the first `done`. */
export function turn(side, project, id, text, { onFrame, closeAfter = true, timeout = 30000 } = {}) {
  return new Promise((resolve, reject) => {
    const frames = [];
    const ws = new WebSocket("ws://127.0.0.1:" + PORTS[side] + "/ws/project/" + project + "/chat/" + id + "?providerId=claude&token=" + encodeURIComponent(tokens[side]));
    const timer = setTimeout(() => { ws.close(); reject(Error("turn timeout " + side + " " + frames.map((f) => f.type).join(","))); }, timeout);
    ws.onmessage = (e) => {
      const f = JSON.parse(e.data);
      frames.push(f);
      if (f.type === "session_state" && frames.filter((x) => x.type === "session_state").length === 1) ws.send(JSON.stringify({ type: "message", content: text, clientMessageId: crypto.randomUUID() }));
      onFrame?.(f, ws);
      if (f.type === "done") { clearTimeout(timer); if (closeAfter) ws.close(); resolve({ frames, ws }); }
    };
    ws.onerror = () => { clearTimeout(timer); reject(Error("socket error " + side)); };
  });
}

export function check(label, cond, detail, rsDetail) {
  if (cond) ok(label);
  else if (rsDetail !== undefined) fail(label, detail, rsDetail);
  else if (detail && typeof detail === "object" && "ts" in detail && "rs" in detail) fail(label, detail.ts, detail.rs);
  else fail(label, detail, detail);
}

/** Open /ws/global on both and collect event types; `await events.seen(type)` waits for one on each side. */
export async function globalEvents() {
  const out = { ts: [], rs: [] };
  const sockets = await Promise.all(["ts", "rs"].map((side) => new Promise((resolve, reject) => {
    const ws = new WebSocket("ws://127.0.0.1:" + PORTS[side] + "/ws/global?token=" + tokens[side]);
    ws.onmessage = (m) => { try { out[side].push(JSON.parse(m.data)); } catch {} };
    ws.onopen = () => resolve(ws);
    ws.onerror = reject;
  })));
  return {
    out,
    async seen(type, side) {
      const sides = side ? [side] : ["ts", "rs"];
      for (let i = 0; i < 60; i++) { if (sides.every((s) => out[s].some((e) => e.type === type))) return true; await Bun.sleep(50); }
      return false;
    },
    clear() { out.ts.length = 0; out.rs.length = 0; },
    send(message) { sockets.forEach((s) => s.send(JSON.stringify(message))); },
    close() { sockets.forEach((s) => s.close()); },
  };
}

export function finish(name) {
  console.log("SUMMARY " + name + ": " + record.filter(([s]) => s === "PASS").length + " pass, " + failures.length + " fail");
  if (failures.length) { console.log("FAILED:\n" + failures.join("\n")); process.exit(1); }
}
