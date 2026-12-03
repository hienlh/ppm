#!/usr/bin/env bun
// Comparison & secret-safe neutralization engine for tests/contracts/cutover-compare.sh.
// Never prints tokens, passwords, private keys, webhook URLs, or raw vault/account/MCP secrets.
import { Database } from "bun:sqlite";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a.startsWith("--")) {
      out[a.slice(2)] = argv[++i];
    }
  }
  return out;
}

const args = parseArgs(process.argv.slice(2));

function sha16(text) {
  return createHash("sha256").update(String(text ?? "")).digest("hex").slice(0, 16);
}

function stableJson(value) {
  if (Array.isArray(value)) return `[${value.map(stableJson).join(",")}]`;
  if (value && typeof value === "object") {
    const keys = Object.keys(value).sort();
    return `{${keys.map((k) => `${JSON.stringify(k)}:${stableJson(value[k])}`).join(",")}}`;
  }
  return JSON.stringify(value);
}

function hashValue(value) {
  return sha16(stableJson(value));
}

function scrubString(text) {
  return String(text ?? "")
    .replace(/Bearer\s+[A-Za-z0-9._~+/=-]{8,}/gi, "Bearer [REDACTED]")
    .replace(/-----BEGIN [A-Z0-9 ]+-----[\s\S]*?-----END [A-Z0-9 ]+-----/g, "[REDACTED_KEY]")
    .replace(/\b(sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{16,}|xox[bpa]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{20,})\b/g, "[REDACTED]")
    .replace(/([a-z][a-z0-9+.-]*:\/\/)([^/\s:@]+):([^/\s@]+)@/gi, "$1[REDACTED]@")
    .replace(/\b[0-9]{7,12}:[A-Za-z0-9_-]{25,}\b/g, "[REDACTED_BOT_TOKEN]")
    .replace(/\b[A-Fa-f0-9]{48,}\b/g, "[REDACTED_HEX]");
}

function safeStr(val, max = 140) {
  const s = scrubString(typeof val === "string" ? val : JSON.stringify(val));
  return s.length > max ? `${s.slice(0, max)}...` : s;
}

function tableExists(db, name) {
  return !!db.query("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?").get(name);
}

function kvTable(db, side) {
  if (side === "ts") return tableExists(db, "config") ? "config" : null;
  if (tableExists(db, "settings")) return "settings";
  if (tableExists(db, "config")) return "config";
  return null;
}

function readKvJson(db, table, key) {
  if (!table) return undefined;
  const row = db.query(`SELECT value FROM ${table} WHERE key=?`).get(key);
  if (!row || row.value == null) return undefined;
  try {
    return JSON.parse(row.value);
  } catch {
    return row.value;
  }
}

function writeKvJson(db, table, key, value) {
  if (!table) return;
  db.query(
    `INSERT INTO ${table}(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value=excluded.value`,
  ).run(key, JSON.stringify(value));
}

function deleteKv(db, table, key) {
  if (!table) return;
  db.query(`DELETE FROM ${table} WHERE key=?`).run(key);
}

function readAuthToken(db, side) {
  if (side === "ts") {
    const t = kvTable(db, "ts");
    const auth = readKvJson(db, t, "auth");
    if (auth && typeof auth === "object" && typeof auth.token === "string") return auth.token;
    return null;
  }
  if (tableExists(db, "auth")) {
    const row = db.query("SELECT token FROM auth LIMIT 1").get();
    if (row && typeof row.token === "string") return row.token;
  }
  const t = kvTable(db, "rs");
  const auth = readKvJson(db, t, "auth");
  if (auth && typeof auth === "object" && typeof auth.token === "string") return auth.token;
  return null;
}

function readPreBootSnapshot(db, side) {
  const kv = kvTable(db, side);
  const schedulesEnabled = tableExists(db, "schedules")
    ? db
        .query("SELECT id, enabled FROM schedules ORDER BY id")
        .all()
        .map((r) => ({ id: Number(r.id), enabled: Boolean(r.enabled) }))
    : null;

  const assistantWatches = tableExists(db, "assistant_watches")
    ? db
        .query(
          "SELECT id, assistant_session_id, target_session_id, target_project, target_provider, status, armed_running, created_at, expires_at FROM assistant_watches ORDER BY id",
        )
        .all()
        .map((r) => ({
          id: String(r.id),
          assistantSessionId: r.assistant_session_id ?? null,
          targetSessionId: r.target_session_id ?? null,
          targetProject: r.target_project ?? null,
          targetProvider: r.target_provider ?? null,
          status: r.status ?? null,
          armedRunning: Boolean(r.armed_running),
          createdAt: r.created_at ?? null,
          expiresAt: r.expires_at ?? null,
        }))
    : null;

  const jiraWatchersEnabled = tableExists(db, "jira_watchers")
    ? db
        .query("SELECT id, enabled FROM jira_watchers ORDER BY id")
        .all()
        .map((r) => ({ id: Number(r.id), enabled: Boolean(r.enabled) }))
    : null;

  const notif = readKvJson(db, kv, "notifications");
  const ntfy = readKvJson(db, kv, "ntfy");
  const telegram = readKvJson(db, kv, "telegram");
  const clawbot = readKvJson(db, kv, "clawbot");
  const fcm = readKvJson(db, kv, "fcm");
  const pushSubs = readKvJson(db, kv, "web_push_subscriptions");
  const tunnel = readKvJson(db, kv, "tunnel");
  const shareHost = readKvJson(db, kv, "share_host");
  const assistant = readKvJson(db, kv, "assistant");

  const obj = (v) => (v && typeof v === "object" && !Array.isArray(v) ? v : {});
  const nonEmpty = (v) => typeof v === "string" && v.trim().length > 0;

  const outwardFlags = {
    notifications: {
      delay_seconds: Number(obj(notif).delay_seconds ?? 0),
      telegram: Boolean(obj(notif).telegram),
      ntfy: Boolean(obj(notif).ntfy),
      events: obj(obj(notif).events),
    },
    ntfy: {
      enabled: Boolean(obj(ntfy).enabled),
      configured: nonEmpty(obj(ntfy).topic) || nonEmpty(obj(ntfy).url) || nonEmpty(obj(ntfy).server),
    },
    telegram: {
      enabled: Boolean(obj(telegram).enabled),
      configured: nonEmpty(obj(telegram).bot_token) || nonEmpty(obj(telegram).token),
    },
    clawbot: {
      enabled: Boolean(obj(clawbot).enabled),
      configured: nonEmpty(obj(clawbot).bot_token) || nonEmpty(obj(clawbot).token),
    },
    fcm: {
      enabled: Boolean(obj(fcm).enabled),
      configured: nonEmpty(obj(fcm).project_id) || nonEmpty(obj(fcm).service_account) || nonEmpty(obj(fcm).token),
    },
    webPushSubscriptionCount: Array.isArray(pushSubs) ? pushSubs.length : 0,
    tunnel: {
      enabled: Boolean(obj(tunnel).enabled),
    },
    shareHost: {
      enabled: Boolean(obj(shareHost).enabled),
    },
    assistant: {
      enabled: obj(assistant).enabled === undefined ? null : Boolean(obj(assistant).enabled),
      restart_news: obj(assistant).restart_news === undefined ? null : Boolean(obj(assistant).restart_news),
      act_on_own: obj(assistant).act_on_own === undefined ? null : Boolean(obj(assistant).act_on_own),
    },
  };

  return { schedulesEnabled, assistantWatches, jiraWatchersEnabled, outwardFlags };
}

function neutralizeOutwardDb(db, side) {
  const kv = kvTable(db, side);
  db.exec("BEGIN IMMEDIATE");
  try {
    if (tableExists(db, "schedules")) {
      db.exec("UPDATE schedules SET enabled = 0");
    }
    if (tableExists(db, "assistant_watches")) {
      db.exec("UPDATE assistant_watches SET status = 'cancelled' WHERE status = 'active'");
    }
    if (tableExists(db, "jira_watchers")) {
      db.exec("UPDATE jira_watchers SET enabled = 0");
    }
    if (kv) {
      const notif = readKvJson(db, kv, "notifications");
      if (notif && typeof notif === "object" && !Array.isArray(notif)) {
        writeKvJson(db, kv, "notifications", {
          ...notif,
          telegram: false,
          ntfy: false,
          ...(Object.prototype.hasOwnProperty.call(notif, "push") ? { push: false } : {}),
          ...(Object.prototype.hasOwnProperty.call(notif, "fcm") ? { fcm: false } : {}),
        });
      }
      for (const k of ["ntfy", "telegram", "clawbot", "ppmbot_telegram", "fcm", "tunnel", "share_host"]) {
        const val = readKvJson(db, kv, k);
        if (val && typeof val === "object" && !Array.isArray(val)) {
          const next = { ...val, enabled: false };
          if (Object.prototype.hasOwnProperty.call(next, "auto_start")) next.auto_start = false;
          writeKvJson(db, kv, k, next);
        }
      }
      if (readKvJson(db, kv, "web_push_subscriptions") !== undefined) {
        writeKvJson(db, kv, "web_push_subscriptions", []);
      }
      const assistant = readKvJson(db, kv, "assistant");
      if (assistant && typeof assistant === "object" && !Array.isArray(assistant)) {
        const next = { ...assistant, restart_news: false, act_on_own: false };
        if (next.digest && typeof next.digest === "object") {
          next.digest = { ...next.digest, enabled: false };
        }
        writeKvJson(db, kv, "assistant", next);
      } else {
        writeKvJson(db, kv, "assistant", { restart_news: false, act_on_own: false });
      }
      deleteKv(db, kv, "assistant_restart_news");
      deleteKv(db, kv, "assistant_wake_turns");
    }
    db.exec("COMMIT");
  } catch (e) {
    db.exec("ROLLBACK");
    throw e;
  }
}

if (args.phase === "pre-boot") {
  const tsDb = new Database(args["ts-db"]);
  const rsDb = new Database(args["rs-db"]);
  try {
    const tsToken = readAuthToken(tsDb, "ts");
    const rsToken = readAuthToken(rsDb, "rs");
    const preBoot = {
      authToken: {
        match: Boolean(tsToken && rsToken && tsToken === rsToken),
        tsPresent: Boolean(tsToken),
        rsPresent: Boolean(rsToken),
        tsLen: tsToken ? tsToken.length : 0,
        rsLen: rsToken ? rsToken.length : 0,
      },
      ts: readPreBootSnapshot(tsDb, "ts"),
      rs: readPreBootSnapshot(rsDb, "rs"),
    };
    neutralizeOutwardDb(tsDb, "ts");
    neutralizeOutwardDb(rsDb, "rs");
    writeFileSync(args.out, JSON.stringify(preBoot, null, 2), { mode: 0o600 });
  } finally {
    tsDb.close();
    rsDb.close();
  }
  process.exit(0);
}

if (args.phase !== "compare") {
  console.error("Usage: cutover-compare.mjs --phase pre-boot|compare ...");
  process.exit(2);
}

// ---- Phase: compare ----
const tsPort = Number(args["ts-port"]);
const rsPort = Number(args["rs-port"]);
const tsHome = args["ts-home"];
const rsHome = args["rs-home"];
const sourceHome = args["source-home"];
const preBoot = JSON.parse(readFileSync(args["pre-boot"], "utf8"));
let importReport = null;
try {
  importReport = JSON.parse(readFileSync(args["import-report"], "utf8"));
} catch {}

// Read bearer tokens strictly in memory; never log or serialize.
const tsDbRo = new Database(join(tsHome, "ppm.db"), { readonly: true });
const rsDbRo = new Database(join(rsHome, "ppm-rs.db"), { readonly: true });
const tokens = {
  ts: readAuthToken(tsDbRo, "ts"),
  rs: readAuthToken(rsDbRo, "rs"),
};
tsDbRo.close();
rsDbRo.close();

function maskPathStr(str) {
  if (typeof str !== "string") return str;
  let out = str;
  for (const p of [tsHome, rsHome, sourceHome].filter(Boolean)) {
    out = out.split(p).join("@PPM_HOME");
  }
  return out;
}

function maskPathsDeep(val) {
  if (typeof val === "string") return maskPathStr(val);
  if (Array.isArray(val)) return val.map(maskPathsDeep);
  if (val && typeof val === "object") {
    const out = {};
    for (const [k, v] of Object.entries(val)) out[k] = maskPathsDeep(v);
    return out;
  }
  return val;
}

async function apiGet(side, path, tokenOverride) {
  const port = side === "ts" ? tsPort : rsPort;
  const tok = tokenOverride !== undefined ? tokenOverride : tokens[side];
  const headers = {};
  if (tok) headers.Authorization = `Bearer ${tok}`;
  try {
    const res = await fetch(`http://127.0.0.1:${port}${path}`, {
      headers,
      redirect: "manual",
      signal: AbortSignal.timeout(15_000),
    });
    const text = await res.text();
    let json = null;
    try {
      json = JSON.parse(text);
    } catch {}
    return { status: res.status, ok: res.ok, json, rawLen: text.length };
  } catch (e) {
    return { status: 0, ok: false, json: null, error: String(e?.message ?? e) };
  }
}

async function getBoth(path) {
  const [ts, rs] = await Promise.all([apiGet("ts", path), apiGet("rs", path)]);
  return { ts, rs };
}

function firstDiff(a, b, path = "") {
  if (a === b) return null;
  if (a && b && typeof a === "object" && typeof b === "object") {
    if (Array.isArray(a) !== Array.isArray(b)) {
      return `${path || "/"} type ts=${Array.isArray(a) ? "array" : "object"} rs=${Array.isArray(b) ? "array" : "object"}`;
    }
    if (Array.isArray(a)) {
      if (a.length !== b.length) {
        return `${path || "/"}.length ts=${a.length} rs=${b.length}`;
      }
      for (let i = 0; i < a.length; i++) {
        const d = firstDiff(a[i], b[i], `${path}[${i}]`);
        if (d) return d;
      }
      return null;
    }
    const keys = Array.from(new Set([...Object.keys(a), ...Object.keys(b)])).sort();
    for (const k of keys) {
      const d = firstDiff(a[k], b[k], `${path}.${k}`);
      if (d) return d;
    }
    return null;
  }
  if (stableJson(a) === stableJson(b)) return null;
  return `${path || "/"} ts=${safeStr(a, 70)} rs=${safeStr(b, 70)}`;
}

const rows = [];
function addRow(category, pass, tsSummary, rsSummary, details) {
  rows.push({
    category,
    status: pass ? "PASS" : "DIFF",
    ts: String(tsSummary),
    rs: String(rsSummary),
    details: scrubString(details),
  });
}

function unwrapData(resp) {
  if (!resp || resp.status !== 200 || !resp.json || resp.json.ok !== true) return null;
  return resp.json.data;
}

// 1. Auth token preservation (and cross-server auth check using TS token on RS)
{
  const crossCheck = tokens.ts ? await apiGet("rs", "/api/projects", tokens.ts) : { status: 0 };
  const pass = preBoot.authToken.match && crossCheck.status === 200;
  addRow(
    "auth-token",
    pass,
    preBoot.authToken.tsPresent ? `len=${preBoot.authToken.tsLen}` : "missing",
    preBoot.authToken.rsPresent ? `len=${preBoot.authToken.rsLen}` : "missing",
    pass
      ? "bearer token preserved & accepted by Rust"
      : `match=${preBoot.authToken.match} crossAuthStatus=${crossCheck.status}`,
  );
}

// 2. Pre-boot outward flags parity (before neutralization)
{
  const tsSnap = {
    schedulesEnabled: preBoot.ts.schedulesEnabled,
    jiraWatchersEnabled: preBoot.ts.jiraWatchersEnabled,
    outwardFlags: preBoot.ts.outwardFlags,
  };
  const rsSnap = {
    schedulesEnabled: preBoot.rs.schedulesEnabled,
    jiraWatchersEnabled: preBoot.rs.jiraWatchersEnabled,
    outwardFlags: preBoot.rs.outwardFlags,
  };
  const d = firstDiff(tsSnap, rsSnap);
  addRow(
    "preboot-outward-flags",
    !d,
    `sched=${tsSnap.schedulesEnabled?.length ?? "n/a"}`,
    `sched=${rsSnap.schedulesEnabled?.length ?? "n/a"}`,
    d ? d : "enabled flags & channel config parity before neutralization",
  );
}

// 3. Projects
const projectsResp = await getBoth("/api/projects");
let projectNames = [];
{
  const normProj = (resp) => {
    const data = unwrapData(resp);
    if (!Array.isArray(data)) return { status: resp.status, error: resp.json?.error ?? "non-array" };
    return data
      .map((p) => ({
        name: p.name ?? null,
        path: maskPathStr(p.path ?? null),
        color: p.color ?? null,
        tags: Array.isArray(p.tags) ? [...p.tags].sort() : [],
      }))
      .sort((a, b) => String(a.name).localeCompare(String(b.name)));
  };
  const a = normProj(projectsResp.ts);
  const b = normProj(projectsResp.rs);
  const d = firstDiff(a, b);
  const names = new Set();
  if (Array.isArray(a)) for (const p of a) if (p.name) names.add(p.name);
  if (Array.isArray(b)) for (const p of b) if (p.name) names.add(p.name);
  projectNames = Array.from(names).sort();
  addRow(
    "projects",
    !d,
    Array.isArray(a) ? a.length : `HTTP ${projectsResp.ts.status}`,
    Array.isArray(b) ? b.length : `HTTP ${projectsResp.rs.status}`,
    d ? d : "names, paths, colors, tags match",
  );
}

// 4. Chat session list per project (paginated; ids, titles, pins, providers)
{
  const targets = [...projectNames, "__assistant__"];
  let tsTotal = 0;
  let rsTotal = 0;
  let overlapTotal = 0;
  let overlapTitleDiffs = 0;
  let overlapPinDiffs = 0;
  let tsPinnedTotal = 0;
  let tsPinnedMatched = 0;
  const provCount = { ts: {}, rs: {} };
  const diffs = [];

  async function fetchAllSessions(side, name) {
    const out = [];
    const seen = new Set();
    let offset = 0;
    const limit = 200;
    for (let page = 0; page < 25; page++) {
      const resp = await apiGet(
        side,
        `/api/project/${encodeURIComponent(name)}/chat/sessions?limit=${limit}&offset=${offset}`,
      );
      if (resp.status !== 200) return { error: `HTTP ${resp.status}` };
      const data = unwrapData(resp);
      const list = Array.isArray(data) ? data : Array.isArray(data?.sessions) ? data.sessions : null;
      if (!list) return { error: `unexpected shape (${typeof data})` };
      for (const s of list) {
        const id = s.id ?? null;
        if (id && seen.has(id)) continue;
        if (id) seen.add(id);
        out.push({
          id,
          title: s.title ?? null,
          pinned: Boolean(s.isPinned ?? s.pinned),
          providerId: s.providerId ?? s.provider ?? "claude",
          archive: s.archive ?? (s.archived ? "archived" : null),
        });
      }
      if (!data?.hasMore || list.length === 0) break;
      offset += limit;
    }
    return { items: out.sort((x, y) => String(x.id).localeCompare(String(y.id))) };
  }

  for (const name of targets) {
    const [aRes, bRes] = await Promise.all([fetchAllSessions("ts", name), fetchAllSessions("rs", name)]);
    if (aRes.error || bRes.error) {
      diffs.push(`${name}(ts=${aRes.error ?? "ok"} rs=${bRes.error ?? "ok"})`);
      continue;
    }
    const a = aRes.items;
    const b = bRes.items;
    tsTotal += a.length;
    rsTotal += b.length;
    for (const x of a) provCount.ts[x.providerId] = (provCount.ts[x.providerId] ?? 0) + 1;
    for (const y of b) provCount.rs[y.providerId] = (provCount.rs[y.providerId] ?? 0) + 1;

    const aMap = new Map(a.map((x) => [x.id, x]));
    const bMap = new Map(b.map((x) => [x.id, x]));
    let missingRs = 0;
    let extraRs = 0;
    let titleDiff = 0;
    let pinDiff = 0;
    let otherDiff = 0;
    for (const [id, x] of aMap) {
      if (x.pinned) tsPinnedTotal++;
      const y = bMap.get(id);
      if (!y) {
        missingRs++;
      } else {
        overlapTotal++;
        if (x.pinned && y.pinned) tsPinnedMatched++;
        if (x.title !== y.title) {
          titleDiff++;
          overlapTitleDiffs++;
        } else if (x.pinned !== y.pinned) {
          pinDiff++;
          overlapPinDiffs++;
        } else if (stableJson(x) !== stableJson(y)) {
          otherDiff++;
        }
      }
    }
    for (const id of bMap.keys()) if (!aMap.has(id)) extraRs++;
    if (missingRs || extraRs || titleDiff || pinDiff || otherDiff) {
      diffs.push(
        `${name}(ts=${a.length} rs=${b.length} miss=${missingRs} extra=${extraRs} title=${titleDiff} pin=${pinDiff})`,
      );
    }
  }
  const fmtProv = (m) =>
    Object.entries(m)
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([k, v]) => `${k}:${v}`)
      .join(",");
  addRow(
    "chat-sessions",
    diffs.length === 0,
    `${tsTotal}/${targets.length}p`,
    `${rsTotal}/${targets.length}p`,
    diffs.length === 0
      ? `all ${targets.length} projects match (${fmtProv(provCount.ts)})`
      : `prov ts[${fmtProv(provCount.ts)}] rs[${fmtProv(provCount.rs)}]; ${diffs.slice(0, 3).join("; ")}`,
  );
  addRow(
    "chat-titles-pins",
    overlapTitleDiffs === 0 && overlapPinDiffs === 0 && tsPinnedMatched === tsPinnedTotal,
    `pins=${tsPinnedTotal}`,
    `ovl=${overlapTotal}`,
    overlapTitleDiffs === 0 && overlapPinDiffs === 0 && tsPinnedMatched === tsPinnedTotal
      ? `0 title diffs, 0 pin diffs across ${overlapTotal} overlapping sessions (${tsPinnedMatched}/${tsPinnedTotal} pins preserved)`
      : `titleDiff=${overlapTitleDiffs} pinDiff=${overlapPinDiffs} pinsMatched=${tsPinnedMatched}/${tsPinnedTotal}`,
  );
}

// 5. Accounts (Claude, Codex, Antigravity — strict non-secret allowlist ONLY)
{
  const claude = await getBoth("/api/accounts");
  const claudeSettings = await getBoth("/api/accounts/settings");
  const normClaude = (listResp, setResp) => {
    const listData = unwrapData(listResp);
    const items = Array.isArray(listData) ? listData : Array.isArray(listData?.accounts) ? listData.accounts : null;
    const setData = unwrapData(setResp);
    return {
      status: listResp.status,
      settingsStatus: setResp.status,
      settings: setData
        ? {
            strategy: setData.strategy ?? null,
            maxRetry: setData.maxRetry ?? null,
            cooldownEnabled: Boolean(setData.cooldownEnabled),
            activeCount: setData.activeCount ?? null,
          }
        : null,
      accounts: items
        ? items
            .map((a) => ({
              id: a.id ?? null,
              label: a.label ?? a.name ?? null,
              email: a.email ?? null,
              status: a.status ?? null,
              planType: a.planType ?? a.plan_type ?? null,
              priority: a.priority ?? null,
              cooldownUntil: a.cooldownUntil ?? a.cooldown_until ?? null,
            }))
            .sort((x, y) => String(x.id).localeCompare(String(y.id)))
        : null,
    };
  };
  const a = normClaude(claude.ts, claudeSettings.ts);
  const b = normClaude(claude.rs, claudeSettings.rs);
  const d = firstDiff(a, b);
  addRow(
    "accounts-claude",
    !d,
    a.accounts ? a.accounts.length : `HTTP ${claude.ts.status}`,
    b.accounts ? b.accounts.length : `HTTP ${claude.rs.status}`,
    d ? d : "metadata & rotation settings match (tokens excluded)",
  );
}

{
  const codex = await getBoth("/api/codex-accounts");
  const normCodex = (resp) => {
    const data = unwrapData(resp);
    if (!data) return { status: resp.status };
    const items = Array.isArray(data) ? data : Array.isArray(data.accounts) ? data.accounts : [];
    return {
      status: resp.status,
      strategy: data.strategy ?? null,
      accounts: items
        .map((a) => ({
          id: a.id ?? null,
          label: a.label ?? a.name ?? null,
          email: a.email ?? null,
          status: a.status ?? null,
          planType: a.planType ?? a.plan_type ?? null,
          authMode: a.authMode ?? a.auth_mode ?? null,
          signedOut: Boolean(a.signedOut),
        }))
        .sort((x, y) => String(x.id).localeCompare(String(y.id))),
    };
  };
  const a = normCodex(codex.ts);
  const b = normCodex(codex.rs);
  const d = firstDiff(a, b);
  addRow(
    "accounts-codex",
    !d,
    a.accounts ? a.accounts.length : `HTTP ${codex.ts.status}`,
    b.accounts ? b.accounts.length : `HTTP ${codex.rs.status}`,
    d ? d : "metadata & strategy match (tokens excluded)",
  );
}

{
  const agy = await getBoth("/api/antigravity-accounts");
  const normAgy = (resp) => {
    const data = unwrapData(resp);
    if (!data) return { status: resp.status };
    const items = Array.isArray(data) ? data : Array.isArray(data.accounts) ? data.accounts : [];
    return {
      status: resp.status,
      strategy: data.strategy ?? null,
      accounts: items
        .map((a) => ({
          id: a.id ?? null,
          label: a.label ?? null,
          email: a.email ?? null,
          planType: a.planType ?? null,
          status: a.status ?? null,
          home: maskPathStr(a.home ?? null),
        }))
        .sort((x, y) => String(x.id).localeCompare(String(y.id))),
    };
  };
  const a = normAgy(agy.ts);
  const b = normAgy(agy.rs);
  const d = firstDiff(a, b);
  addRow(
    "accounts-antigravity",
    !d,
    a.accounts ? a.accounts.length : `HTTP ${agy.ts.status}`,
    b.accounts ? b.accounts.length : `HTTP ${agy.rs.status}`,
    d ? d : "metadata & strategy match (tokens excluded)",
  );
}

// 6. Schedules (secret input values excluded; prompts/scripts hashed)
{
  const sched = await getBoth("/api/schedules");
  const normSched = (resp) => {
    const data = unwrapData(resp);
    const items = Array.isArray(data) ? data : Array.isArray(data?.schedules) ? data.schedules : null;
    if (!items) return { status: resp.status };
    return items
      .map((s) => {
        const inputs = Array.isArray(s.inputs)
          ? s.inputs.map((inp) => ({
              key: inp.key ?? null,
              type: inp.type ?? null,
              required: Boolean(inp.required),
            }))
          : [];
        return {
          id: s.id ?? null,
          name: s.name ?? null,
          kind: s.kind ?? null,
          project: s.project ?? s.projectName ?? null,
          cron: s.cron ?? null,
          timezone: s.timezone ?? null,
          mode: s.mode ?? null,
          enabled: Boolean(s.enabled),
          recurring: s.recurring === undefined ? null : Boolean(s.recurring),
          sessionId: s.sessionId ?? s.ownerSessionId ?? s.owner?.sessionId ?? null,
          permissionMode: s.permissionMode ?? null,
          timeoutMinutes: s.timeoutMinutes ?? null,
          promptSha: s.prompt != null ? sha16(maskPathStr(s.prompt)) : null,
          scriptSha: s.script != null ? sha16(maskPathStr(s.script)) : null,
          inputs,
        };
      })
      .sort((x, y) => Number(x.id ?? 0) - Number(y.id ?? 0));
  };
  const a = normSched(sched.ts);
  const b = normSched(sched.rs);
  const d = firstDiff(a, b);
  addRow(
    "schedules",
    !d,
    Array.isArray(a) ? a.length : `HTTP ${sched.ts.status}`,
    Array.isArray(b) ? b.length : `HTTP ${sched.rs.status}`,
    d ? d : "definitions, crons, owners & prompt/script hashes match",
  );
}

// 7. Tasks (projects setup + all tasks including closed & snoozed)
{
  const tp = await getBoth("/api/tasks/projects");
  const tl = await getBoth("/api/tasks?project=all&closed=1&snoozed=1");
  const normTasks = (projResp, listResp) => {
    const pData = unwrapData(projResp);
    const lData = unwrapData(listResp);
    const projects = Array.isArray(pData) ? pData : Array.isArray(pData?.projects) ? pData.projects : null;
    const tasks = Array.isArray(lData?.tasks) ? lData.tasks : Array.isArray(lData) ? lData : null;
    return {
      projStatus: projResp.status,
      listStatus: listResp.status,
      projects: projects
        ? projects
            .map((p) => ({
              project: p.project ?? p.name ?? null,
              enabled: Boolean(p.enabled),
              statusCount: Array.isArray(p.statuses) ? p.statuses.length : null,
              memberCount: Array.isArray(p.members) ? p.members.length : null,
              fieldCount: Array.isArray(p.fields) ? p.fields.length : null,
            }))
            .sort((x, y) => String(x.project).localeCompare(String(y.project)))
        : null,
      tasks: tasks
        ? tasks
            .map((t) => ({
              id: t.id ?? null,
              number: t.number ?? null,
              project: t.project ?? t.projectName ?? null,
              titleSha: sha16(t.title ?? ""),
              statusId: t.statusId ?? null,
              baseGroup: t.baseGroup ?? null,
              urgency: t.urgency ?? null,
              effectiveUrgency: t.effectiveUrgency ?? null,
              importance: t.importance ?? null,
              assigneeId: t.assigneeId ?? t.assignee?.id ?? null,
              tags: Array.isArray(t.tags) ? [...t.tags].sort() : [],
              snoozedUntil: t.snoozedUntil ?? t.snooze?.until ?? null,
              revision: t.revision ?? null,
            }))
            .sort((x, y) => String(x.id).localeCompare(String(y.id)))
        : null,
    };
  };
  const a = normTasks(tp.ts, tl.ts);
  const b = normTasks(tp.rs, tl.rs);
  const d = firstDiff(a, b);
  addRow(
    "tasks",
    !d,
    a.tasks ? `${a.tasks.length}/${a.projects?.length ?? 0}p` : `HTTP ${tl.ts.status}`,
    b.tasks ? `${b.tasks.length}/${b.projects?.length ?? 0}p` : `HTTP ${tl.rs.status}`,
    d ? d : "task projects, statuses & all tasks (open/closed/snoozed) match",
  );
}

// 8. Journal (settings, days list, and recent days page hashes)
{
  const jSet = await getBoth("/api/journal/settings");
  const jDays = await getBoth("/api/journal/days?project=all&limit=400");
  const normDays = (resp) => {
    const data = unwrapData(resp);
    const items = Array.isArray(data?.days) ? data.days : Array.isArray(data) ? data : null;
    if (!items) return { status: resp.status };
    return items.map((d) => ({
      day: typeof d === "string" ? d : d.day ?? null,
      projects: Array.isArray(d?.projects) ? [...d.projects].sort() : undefined,
    }));
  };
  const aDays = normDays(jDays.ts);
  const bDays = normDays(jDays.rs);
  const sampleDays = Array.from(
    new Set([
      ...(Array.isArray(aDays) ? aDays.slice(0, 10).map((d) => d.day) : []),
      ...(Array.isArray(bDays) ? bDays.slice(0, 10).map((d) => d.day) : []),
    ]),
  )
    .filter(Boolean)
    .slice(0, 10);

  const dayPages = { ts: {}, rs: {} };
  for (const day of sampleDays) {
    const r = await getBoth(`/api/journal/day/${encodeURIComponent(day)}?project=all`);
    for (const side of ["ts", "rs"]) {
      const data = unwrapData(r[side]);
      if (!data) {
        dayPages[side][day] = { status: r[side].status };
      } else {
        const sum = data.summary;
        const pages = Array.isArray(data.pages) ? data.pages : [];
        dayPages[side][day] = {
          summary: sum
            ? { revision: sum.revision ?? 0, bodyLen: (sum.body ?? "").length, bodySha: sha16(sum.body ?? "") }
            : null,
          pages: pages
            .map((p) => ({
              project: p.project ?? null,
              revision: p.revision ?? 0,
              bodyLen: (p.body ?? "").length,
              bodySha: sha16(p.body ?? ""),
            }))
            .sort((x, y) => String(x.project).localeCompare(String(y.project))),
        };
      }
    }
  }
  const a = { settingsStatus: jSet.ts.status, settings: unwrapData(jSet.ts), days: aDays, samplePages: dayPages.ts };
  const b = { settingsStatus: jSet.rs.status, settings: unwrapData(jSet.rs), days: bDays, samplePages: dayPages.rs };
  const d = firstDiff(a, b);
  addRow(
    "journal",
    !d,
    Array.isArray(aDays) ? `${aDays.length}d` : `HTTP ${jDays.ts.status}`,
    Array.isArray(bDays) ? `${bDays.length}d` : `HTTP ${jDays.rs.status}`,
    d ? d : `settings, ${Array.isArray(aDays) ? aDays.length : 0} days & ${sampleDays.length} recent day hashes match`,
  );
}

// 9. Org & rules
{
  const org = await getBoth("/api/org");
  const normOrg = (resp) => {
    const data = unwrapData(resp);
    if (!data) return { status: resp.status };
    const clean = maskPathsDeep(data);
    const projects = Array.isArray(clean.projects)
      ? clean.projects
          .map((p) => ({
            projectName: p.projectName ?? p.name ?? null,
            managerId: p.manager?.sessionId ?? null,
            departmentCount: Array.isArray(p.departments) ? p.departments.length : 0,
            memberCount: Array.isArray(p.members) ? p.members.length : 0,
          }))
          .sort((a, b) => String(a.projectName).localeCompare(String(b.projectName)))
      : null;
    return {
      status: resp.status,
      enabled: Boolean(clean.enabled ?? clean.org?.enabled),
      assistantMain: clean.assistant?.sessionId ?? null,
      projects,
    };
  };
  const aOrg = normOrg(org.ts);
  const bOrg = normOrg(org.rs);
  const layerDiffs = [];
  if (aOrg.enabled || bOrg.enabled) {
    const glob = await getBoth("/api/org/rules/layer?kind=global&id=*");
    const normLayer = (resp) => {
      const d = unwrapData(resp);
      if (!d) return { status: resp.status };
      const l = d.detail?.layer ?? d.layer ?? d;
      return {
        status: resp.status,
        lines: l.lines ?? null,
        pendingHash: l.pendingHash ?? null,
        approvedSha: l.approved != null ? sha16(l.approved) : null,
        acceptedSha: l.accepted != null ? sha16(l.accepted) : null,
        proposedSha: l.proposed != null ? sha16(l.proposed) : null,
      };
    };
    const gd = firstDiff(normLayer(glob.ts), normLayer(glob.rs));
    if (gd) layerDiffs.push(`global(${gd})`);
    for (const p of projectNames) {
      const m = await getBoth(`/api/org/rules/merged?project=${encodeURIComponent(p)}`);
      const normMerged = (resp) => {
        const d = unwrapData(resp);
        if (!d) return { status: resp.status };
        const v = d.view ?? d;
        return {
          status: resp.status,
          lines: v.lines ?? null,
          bytes: v.bytes ?? null,
          textSha: sha16(v.text ?? ""),
        };
      };
      const md = firstDiff(normMerged(m.ts), normMerged(m.rs));
      if (md) layerDiffs.push(`merged:${p}(${md})`);
    }
  }
  const d = firstDiff(aOrg, bOrg) || (layerDiffs.length ? layerDiffs.slice(0, 2).join("; ") : null);
  const countOrg = (o) =>
    Array.isArray(o.projects)
      ? `${o.enabled ? "on" : "off"}(${o.projects.filter((p) => p.managerId).length}mgr)`
      : `HTTP ${o.status}`;
  addRow(
    "org-rules",
    !d,
    countOrg(aOrg),
    countOrg(bOrg),
    d ? d : "org chart, global layer & merged project rules match",
  );
}

// 10. Managers & manager rules
{
  const mgrs = await getBoth("/api/assistant/managers");
  const normMgrs = (resp) => {
    const data = unwrapData(resp);
    const list = Array.isArray(data) ? data : Array.isArray(data?.managers) ? data.managers : null;
    if (!list) return { status: resp.status };
    return list
      .map((m) => ({
        projectName: m.projectName ?? m.project ?? null,
        projectKey: maskPathStr(m.projectKey ?? null),
        sessionId: m.sessionId ?? null,
        provider: m.provider ?? m.providerId ?? null,
        enabled: m.enabled === undefined ? null : Boolean(m.enabled),
      }))
      .sort((x, y) => String(x.projectName).localeCompare(String(y.projectName)));
  };
  const aList = normMgrs(mgrs.ts);
  const bList = normMgrs(mgrs.rs);
  const rulesDiffs = [];
  const managedProjects = Array.from(
    new Set([
      ...(Array.isArray(aList) ? aList.filter((m) => m.sessionId).map((m) => m.projectName) : []),
      ...(Array.isArray(bList) ? bList.filter((m) => m.sessionId).map((m) => m.projectName) : []),
    ]),
  ).filter(Boolean);
  for (const p of managedProjects) {
    const r = await getBoth(`/api/assistant/managers/${encodeURIComponent(p)}/rules`);
    const normR = (resp) => {
      const d = unwrapData(resp);
      if (!d) return { status: resp.status };
      return {
        status: resp.status,
        pendingHash: d.pendingHash ?? null,
        approvedAt: d.approvedAt ?? null,
        approvedSha: d.approved != null ? sha16(d.approved) : null,
        acceptedSha: d.accepted != null ? sha16(d.accepted) : null,
        proposedSha: d.proposed != null ? sha16(d.proposed) : null,
      };
    };
    const rd = firstDiff(normR(r.ts), normR(r.rs));
    if (rd) rulesDiffs.push(`${p}(${rd})`);
  }
  const d = firstDiff(aList, bList) || (rulesDiffs.length ? rulesDiffs.slice(0, 2).join("; ") : null);
  addRow(
    "managers",
    !d,
    Array.isArray(aList) ? aList.filter((m) => m.sessionId).length : `HTTP ${mgrs.ts.status}`,
    Array.isArray(bList) ? bList.filter((m) => m.sessionId).length : `HTTP ${mgrs.rs.status}`,
    d ? d : "manager chats & per-project manager rules match",
  );
}

// 11. Assistant cards, open cards, waiting counts, main-session & settings
{
  const [cards, openCards, waiting, mainSess, aSet] = await Promise.all([
    getBoth("/api/assistant/cards?limit=100"),
    getBoth("/api/assistant/cards/open"),
    getBoth("/api/assistant/waiting"),
    getBoth("/api/assistant/main-session"),
    getBoth("/api/assistant/settings"),
  ]);
  const normCardList = (resp) => {
    const d = unwrapData(resp);
    const list = Array.isArray(d?.cards) ? d.cards : null;
    if (!list) return { status: resp.status };
    return list.map((c) => ({
      id: c.id ?? null,
      kind: c.kind ?? null,
      status: c.status ?? null,
      projectName: c.projectName ?? null,
      sessionId: c.sessionId ?? null,
      outbound: c.outbound ?? null,
      okOffered: Boolean(c.okOffered),
      createdAt: c.createdAt ?? null,
      updatedAt: c.updatedAt ?? null,
      titleSha: sha16(c.title ?? ""),
      bodySha: sha16(c.body ?? ""),
      payloadSha: hashValue(maskPathsDeep(c.payload ?? null)),
      answerSha: hashValue(c.answer ?? null),
    }));
  };
  const a = {
    cards: normCardList(cards.ts),
    open: normCardList(openCards.ts),
    waiting: unwrapData(waiting.ts),
    mainSession: unwrapData(mainSess.ts),
    settingsHash: hashValue(maskPathsDeep(unwrapData(aSet.ts))),
  };
  const b = {
    cards: normCardList(cards.rs),
    open: normCardList(openCards.rs),
    waiting: unwrapData(waiting.rs),
    mainSession: unwrapData(mainSess.rs),
    settingsHash: hashValue(maskPathsDeep(unwrapData(aSet.rs))),
  };
  const d = firstDiff(a, b);
  addRow(
    "assistant-cards",
    !d,
    Array.isArray(a.cards) ? `${a.cards.length}c/${Array.isArray(a.open) ? a.open.length : 0}o` : `HTTP ${cards.ts.status}`,
    Array.isArray(b.cards) ? `${b.cards.length}c/${Array.isArray(b.open) ? b.open.length : 0}o` : `HTTP ${cards.rs.status}`,
    d ? d : "cards, open cards, waiting, main-session & settings match",
  );
}

// 12. Assistant notes (text hashed, never printed)
{
  const notes = await getBoth("/api/assistant/notes");
  const normNotes = (resp) => {
    const d = unwrapData(resp);
    if (!d || !Array.isArray(d.notes)) return { status: resp.status };
    return {
      used: d.used ?? null,
      cap: d.cap ?? null,
      notes: d.notes.map((n) => ({
        id: n.id ?? null,
        source: n.source ?? null,
        unverified: Boolean(n.unverified),
        createdAt: n.createdAt ?? null,
        updatedAt: n.updatedAt ?? null,
        textLen: (n.text ?? "").length,
        textSha: sha16(n.text ?? ""),
      })),
    };
  };
  const a = normNotes(notes.ts);
  const b = normNotes(notes.rs);
  const d = firstDiff(a, b);
  addRow(
    "assistant-notes",
    !d,
    a.notes ? a.notes.length : `HTTP ${notes.ts.status}`,
    b.notes ? b.notes.length : `HTTP ${notes.rs.status}`,
    d ? d : "note count, used chars & text hashes match",
  );
}

// 13. Assistant watches (pre-boot DB rows before active watches were cancelled)
{
  const a = preBoot.ts.assistantWatches;
  const b = preBoot.rs.assistantWatches;
  const d = firstDiff(a, b);
  addRow(
    "assistant-watches",
    !d,
    Array.isArray(a) ? a.length : "missing",
    Array.isArray(b) ? b.length : "missing",
    d ? d : "pre-boot watch rows match",
  );
}

// 14. Notification settings & channels (strictly allowlisted non-secret fields ONLY)
{
  const [nSet, nPush, nNtfy, nFcm, nTg, sTg, sClaw, sClawPaired] = await Promise.all([
    getBoth("/api/notifications/settings"),
    getBoth("/api/notifications/push"),
    getBoth("/api/notifications/ntfy"),
    getBoth("/api/notifications/fcm"),
    getBoth("/api/notifications/telegram"),
    getBoth("/api/settings/telegram"),
    getBoth("/api/settings/clawbot"),
    getBoth("/api/settings/clawbot/paired"),
  ]);
  const normNotif = (side) => {
    const setD = unwrapData(nSet[side]);
    const pushD = unwrapData(nPush[side]);
    const ntfyD = unwrapData(nNtfy[side]);
    const fcmD = unwrapData(nFcm[side]);
    const tgD = unwrapData(nTg[side]);
    const sTgD = unwrapData(sTg[side]);
    const clawD = unwrapData(sClaw[side]);
    const pairedD = unwrapData(sClawPaired[side]);
    const pairedList = Array.isArray(pairedD) ? pairedD : Array.isArray(pairedD?.chats) ? pairedD.chats : [];
    const tgChats = Array.isArray(tgD?.chats) ? tgD.chats : [];
    return {
      settings: setD
        ? {
            delay_seconds: setD.delay_seconds ?? setD.delaySeconds ?? null,
            telegram: Boolean(setD.telegram),
            ntfy: Boolean(setD.ntfy),
            events: setD.events ?? null,
          }
        : { status: nSet[side].status },
      push: pushD
        ? {
            configured: Boolean(pushD.configured ?? pushD.vapidPublicKey ?? pushD.publicKey),
            count: Array.isArray(pushD.subscriptions) ? pushD.subscriptions.length : Number(pushD.count ?? 0),
          }
        : { status: nPush[side].status },
      ntfy: ntfyD
        ? { enabled: Boolean(ntfyD.enabled), configured: Boolean(ntfyD.configured ?? ntfyD.topic) }
        : { status: nNtfy[side].status },
      fcm: fcmD
        ? { configured: Boolean(fcmD.configured ?? fcmD.enabled) }
        : { status: nFcm[side].status },
      notifyTelegram: tgD
        ? { configured: Boolean(tgD.configured ?? tgD.hasToken), chatCount: tgChats.length }
        : { status: nTg[side].status },
      settingsTelegram: sTgD
        ? { configured: Boolean(sTgD.configured ?? sTgD.hasToken), enabled: Boolean(sTgD.enabled) }
        : { status: sTg[side].status },
      clawbot: clawD
        ? { enabled: Boolean(clawD.enabled), configured: Boolean(clawD.configured ?? clawD.hasToken ?? clawD.bot_token) }
        : { status: sClaw[side].status },
      clawbotPairedCount: pairedList.length,
    };
  };
  const a = normNotif("ts");
  const b = normNotif("rs");
  const d = firstDiff(a, b);
  addRow(
    "notifications",
    !d,
    `paired=${a.clawbotPairedCount}`,
    `paired=${b.clawbotPairedCount}`,
    d ? d : "settings & channel flags match (tokens/keys excluded)",
  );
}

// 15. DB connections (strictly allowlisted metadata; NO passwords/DSNs/SSH keys)
{
  const dbConns = await getBoth("/api/db/connections");
  const normDb = (resp) => {
    const data = unwrapData(resp);
    if (!Array.isArray(data)) return { status: resp.status };
    return data
      .map((c) => ({
        id: c.id ?? null,
        name: c.name ?? null,
        type: c.type ?? null,
        group_name: c.group_name ?? null,
        color: c.color ?? null,
        readonly: Boolean(c.readonly),
        ai_access: Boolean(c.ai_access),
        sort_order: c.sort_order ?? null,
        password_mode: c.password_mode ?? null,
        single_database: Boolean(c.single_database),
        default_database: c.default_database ?? null,
        allowed_databases: Array.isArray(c.allowed_databases) ? [...c.allowed_databases].sort() : [],
        allowed_databases_regex: c.allowed_databases_regex ?? null,
        serverMeta: scrubString(maskPathStr(c.server ?? "")),
      }))
      .sort((x, y) => Number(x.sort_order ?? 0) - Number(y.sort_order ?? 0) || String(x.name).localeCompare(String(y.name)));
  };
  const a = normDb(dbConns.ts);
  const b = normDb(dbConns.rs);
  const d = firstDiff(a, b);
  addRow(
    "db-connections",
    !d,
    Array.isArray(a) ? a.length : `HTTP ${dbConns.ts.status}`,
    Array.isArray(b) ? b.length : `HTTP ${dbConns.rs.status}`,
    d ? d : "names, types, folders & flags match (credentials excluded)",
  );
}

// 16. MCP servers (strictly allowlisted; env/header VALUES excluded, key names kept)
{
  const mcp = await getBoth("/api/settings/mcp");
  const urlOrigin = (raw) => {
    if (typeof raw !== "string" || !raw) return null;
    try {
      const u = new URL(raw);
      return `${u.protocol}//${u.host}${u.pathname}`;
    } catch {
      return "[non-url]";
    }
  };
  const normMcp = (resp) => {
    const data = unwrapData(resp);
    const list = Array.isArray(data)
      ? data
      : data && typeof data === "object" && Array.isArray(data.servers)
        ? data.servers
        : data && typeof data === "object"
          ? Object.entries(data).map(([name, cfg]) => ({ name, config: cfg }))
          : null;
    if (!list) return { status: resp.status };
    return list
      .map((item) => {
        const cfg = item.config && typeof item.config === "object" ? item.config : item;
        return {
          name: item.name ?? null,
          transport: item.transport ?? cfg.type ?? "stdio",
          command: cfg.command ?? null,
          argsCount: Array.isArray(cfg.args) ? cfg.args.length : 0,
          urlOrigin: urlOrigin(cfg.url),
          envKeys: cfg.env && typeof cfg.env === "object" ? Object.keys(cfg.env).sort() : [],
          headerKeys: cfg.headers && typeof cfg.headers === "object" ? Object.keys(cfg.headers).sort() : [],
        };
      })
      .sort((x, y) => String(x.name).localeCompare(String(y.name)));
  };
  const a = normMcp(mcp.ts);
  const b = normMcp(mcp.rs);
  const d = firstDiff(a, b);
  addRow(
    "mcp-servers",
    !d,
    Array.isArray(a) ? a.length : `HTTP ${mcp.ts.status}`,
    Array.isArray(b) ? b.length : `HTTP ${mcp.rs.status}`,
    d ? d : "names, transports, commands & env/header key names match (values excluded)",
  );
}

// 17. Vault status & item list (names, tiers, kinds, file counts ONLY — ZERO values!)
{
  const [vStat, vItems] = await Promise.all([getBoth("/api/vault/status"), getBoth("/api/vault/items")]);
  const normVault = (statResp, itemsResp) => {
    const sData = unwrapData(statResp);
    const iData = unwrapData(itemsResp);
    const items = Array.isArray(iData) ? iData : Array.isArray(iData?.items) ? iData.items : null;
    const tiers = sData?.tiers && typeof sData.tiers === "object"
      ? Object.fromEntries(
          Object.entries(sData.tiers)
            .sort(([a], [b]) => a.localeCompare(b))
            .map(([tier, info]) => [
              tier,
              {
                enabled: Boolean(info?.enabled),
                unlocked: Boolean(info?.unlocked),
                count: Number(info?.count ?? info?.itemCount ?? 0),
              },
            ]),
        )
      : null;
    return {
      statStatus: statResp.status,
      itemsStatus: itemsResp.status,
      tiers,
      items: items
        ? items
            .map((it) => ({
              id: it.id ?? null,
              tier: it.tier ?? null,
              name: it.name ?? null,
              kind: it.kind ?? null,
              fileCount: Array.isArray(it.files) ? it.files.length : Number(it.fileCount ?? 0),
            }))
            .sort((x, y) => String(x.id).localeCompare(String(y.id)))
        : null,
    };
  };
  const a = normVault(vStat.ts, vItems.ts);
  const b = normVault(vStat.rs, vItems.rs);
  const d = firstDiff(a, b);
  addRow(
    "vault-list",
    !d,
    a.items ? a.items.length : `HTTP ${vItems.ts.status}`,
    b.items ? b.items.length : `HTTP ${vItems.rs.status}`,
    d ? d : "tier status & item names/kinds match (values excluded)",
  );
}

// ---- Print report ----
if (importReport && typeof importReport === "object") {
  const warnCount = Array.isArray(importReport.warnings) ? importReport.warnings.length : 0;
  const skipCount = Array.isArray(importReport.skipped) ? importReport.skipped.length : 0;
  const tableCount = importReport.counts && typeof importReport.counts === "object"
    ? Object.keys(importReport.counts).length
    : 0;
  console.log(`Import report: ${tableCount} count entries, ${skipCount} skipped, ${warnCount} warnings\n`);
}

const pad = (s, w) => (s.length >= w ? s : s + " ".repeat(w - s.length));
const header = `${pad("Category", 24)}  ${pad("Status", 6)}  ${pad("TS", 12)}  ${pad("RS", 12)}  Details`;
console.log(header);
console.log("-".repeat(header.length + 28));
let passCount = 0;
let diffCount = 0;
for (const r of rows) {
  if (r.status === "PASS") passCount++;
  else diffCount++;
  console.log(`${pad(r.category, 24)}  ${pad(r.status, 6)}  ${pad(r.ts, 12)}  ${pad(r.rs, 12)}  ${r.details}`);
}
console.log();
console.log(`SUMMARY cutover-compare: ${passCount} pass, ${diffCount} diff (total ${rows.length})`);
process.exit(diffCount === 0 ? 0 : 1);
