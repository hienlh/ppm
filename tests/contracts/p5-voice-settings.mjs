// GET/PUT /api/speech/voice-settings, paired against the reference. Run inside the two-listener scratch namespace.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const listeners = [
  [Number(process.env.PPM_TS_PORT || 8305), process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [Number(process.env.PPM_RS_PORT || 8303), process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];
const clients = listeners.map(([port, home, file, query]) => {
  assert(home?.startsWith("/scratch/"), "run in the scratch namespace");
  const db = new Database(join(home, file), { readonly: true });
  const { token } = db.query(query).get();
  db.close();
  return async (path, method, body, login = true, raw) => {
    const r = await fetch("http://127.0.0.1:" + port + path, {
      method,
      headers: { "Content-Type": "application/json", ...(login ? { Authorization: "Bearer " + token } : {}) },
      body: raw !== undefined ? raw : body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await r.text();
    let parsed = text;
    try { parsed = JSON.parse(text); } catch {}
    return [r.status, parsed];
  };
});

const failures = [];
// Timestamps are the clock of the moment, so they are compared by shape.
const stamps = (v) => JSON.parse(JSON.stringify(v), (_, x) => (typeof x === "string" && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z$/.test(x) ? "<time>" : x));
async function step(label, method, path, body, { raw, login = true } = {}) {
  const [a, b] = await Promise.all(clients.map((c) => c(path, method, body, login, raw)));
  try {
    assert.deepEqual(stamps(b), stamps(a));
    console.log("PASS", label, a[0], JSON.stringify(a[1]).slice(0, 110));
  } catch {
    failures.push(label);
    console.log("FAIL", label, "\n  ts  ", JSON.stringify(a), "\n  rust", JSON.stringify(b));
  }
  return a;
}
const put = (label, body, opts) => step(label, "PUT", "/api/speech/voice-settings", body, opts);
const get = (label, query = "") => step(label, "GET", "/api/speech/voice-settings" + query);

await step("unauthenticated read", "GET", "/api/speech/voice-settings", undefined, { login: false });
await put("unauthenticated write", { enabled: true }, { login: false });
await get("defaults");
await get("unknown project read", "?project=nope");
await get("empty project param", "?project=");

// A project the two servers both hold, with the files the auto-vocabulary reads.
const dir = mkdtempSync("/scratch/voice-project-");
mkdirSync(join(dir, "src"));
writeFileSync(join(dir, "CLAUDE.md"), "# Notes\nUse `ZanderQueue` and `kafka-bridge` here. The ExportPlanner talks to PgBouncer.\n");
writeFileSync(join(dir, "src", "ZanderQueue.ts"), "export const x = 1;\n");
writeFileSync(join(dir, "src", "kafka_bridge.ts"), "export const y = 2;\n");
assert.equal((await Promise.all(clients.map((c) => c("/api/projects", "POST", { name: "voice", path: dir }))))[0][0], 201);
await get("project view, nothing on", "?project=voice");

for (const key of ["enabled", "reviewBeforeSend", "cleanupEnabled", "selfLearning", "learnAutoVocabulary", "learnFromCleanup", "learnFromChat", "weeklySummary", "vietnameseFixes"]) {
  for (const value of [true, false]) await put(`${key}=${value}`, { [key]: value });
  for (const value of ["true", 1, null, [], {}]) await put(`${key}=${JSON.stringify(value)}`, { [key]: value });
}
await put("everything on", { enabled: true, selfLearning: true, learnAutoVocabulary: true });
await get("read after everything on");
await put("cleanup on sets both surfaces", { cleanupEnabled: true });
await put("one surface back to hints", { transcriptFix: { telegram: "hints" } });
await put("surface haiku", { transcriptFix: { composer: "haiku", telegram: "haiku" } });
for (const fix of [{ other: "haiku" }, { composer: "tidy" }, { composer: null }, [], "x", null, 3]) await put("transcriptFix " + JSON.stringify(fix), { transcriptFix: fix });
await put("empty body", {});
for (const raw of ["null", "[]", '"x"', "5", "true", "{", ""]) await put("body " + (raw || "empty"), undefined, { raw });

// The words lists: trimmed, de-duplicated without regard to case, length-limited, at most 200.
await put("words", { words: ["Kubernetes", " kubernetes ", "PgBouncer", "", "  ", "a".repeat(81), "Zürich", "x y"] });
await put("words, many", { words: Array.from({ length: 205 }, (_, i) => "word" + i) });
await put("words, too many", { words: Array.from({ length: 5001 }, (_, i) => "w" + i) });
for (const words of ["x", 5, null, [1], [null], [["a"]], {}]) await put("words " + JSON.stringify(words), { words });
await put("words cleared", { words: [] });
await get("read after the words");

// A project's own lists.
await put("project words need a project", { projectWords: ["Zander"] });
await put("unknown project", { project: "nope", projectWords: ["Zander"] });
for (const project of [3, null, "", []]) await put("project " + JSON.stringify(project), { project, projectWords: ["a"] });
await put("project words", { project: "voice", projectWords: ["Zander", "zander", "ExportPlanner", " Pg Bouncer "] });
await put("project read in the same body", { project: "voice" });
await get("project view", "?project=voice");
await put("project words replaced", { project: "voice", projectWords: ["Zander"] });
await put("global and project at once", { project: "voice", words: ["Global"], projectWords: ["Local"] });
for (const key of ["removeLearned", "restoreBlocked", "skipLearning"]) {
  await put(key + " needs a project", { [key]: ["x"] });
  await put(key + " of nothing", { project: "voice", [key]: ["x"] });
  await put(key + " not a list", { project: "voice", [key]: "x" });
  await put(key + " list of non-strings", { project: "voice", [key]: [1] });
}
await put("skipLearning with no candidates", { project: "voice", skipLearning: ["heard → meant"] });
await get("project view after the no-ops", "?project=voice");

// With self-learning on, the auto-vocabulary comes from the project's own files and notes.
await put("auto vocabulary on", { enabled: true, selfLearning: true, learnAutoVocabulary: true });
await get("auto vocabulary", "?project=voice");
await put("auto vocabulary off", { learnAutoVocabulary: false });
await get("auto vocabulary off", "?project=voice");
await put("self learning off", { selfLearning: false, learnAutoVocabulary: true });
await get("self learning off", "?project=voice");
await put("voice off", { enabled: false, selfLearning: true });
await get("voice off", "?project=voice");
await put("project words past the prompt limit", { enabled: true, project: "voice", projectWords: Array.from({ length: 60 }, (_, i) => "Longword" + String(i).padStart(3, "0") + "abcdefghij") });
await get("a full prompt", "?project=voice");
await put("the assistant's reserved project", { project: "__assistant__", projectWords: ["Hey"] });
await get("the assistant's project", "?project=__assistant__");

// The route under the settings tool's catalog entries.
await put("tool write: enabled", { enabled: true });
await put("tool write: reviewBeforeSend", { reviewBeforeSend: false });
await put("tool write: transcriptFix", { transcriptFix: { composer: "hints" } });
await get("final read", "?project=voice");
await step("method not allowed", "DELETE", "/api/speech/voice-settings");

assert.deepEqual(failures, []);
console.log("voice settings: all steps agree");
