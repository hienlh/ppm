#!/usr/bin/env bun
// Comparison & secret-safe neutralization engine for tests/contracts/cutover-compare.sh.
// Never prints tokens, passwords, private keys, webhook URLs, or raw vault/account/MCP secrets.
import { Database } from "bun:sqlite";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a.startsWith("--")) {
      out[a.slice(2)] = argv[++i];
    }
  }
  return out;
}

export function sha16(text) {
  return createHash("sha256").update(String(text ?? "")).digest("hex").slice(0, 16);
}

export function stableJson(value) {
  if (Array.isArray(value)) return `[${value.map(stableJson).join(",")}]`;
  if (value && typeof value === "object") {
    const keys = Object.keys(value).sort();
    return `{${keys.map((k) => `${JSON.stringify(k)}:${stableJson(value[k])}`).join(",")}}`;
  }
  return JSON.stringify(value);
}

export function hashValue(value) {
  return sha16(stableJson(value));
}

export function scrubString(text) {
  return String(text ?? "")
    // Scrub multiline and truncated PEM blocks FIRST (before any line processing).
    .replace(/-----BEGIN [A-Z0-9 ]+-----[\s\S]*?-----END [A-Z0-9 ]+-----/g, "[REDACTED_KEY]")
    .replace(/-----BEGIN [A-Z0-9 ]+-----[\s\S]*$/g, "[REDACTED_KEY]")
    .replace(/Bearer\s+[A-Za-z0-9._~+/=-]{8,}/gi, "Bearer [REDACTED]")
    .replace(/\b(sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{16,}|xox[bpa]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{20,})\b/g, "[REDACTED]")
    .replace(/([a-z][a-z0-9+.-]*:\/\/)([^/\s:@]+):([^/\s@]+)@/gi, "$1[REDACTED]@")
    .replace(/\b[0-9]{7,12}:[A-Za-z0-9_-]{25,}\b/g, "[REDACTED_BOT_TOKEN]")
    .replace(/\b[A-Fa-f0-9]{48,}\b/g, "[REDACTED_HEX]")
    // Quoted JSON/JS secret fields (e.g. {"password":"SYNTHETIC_CANARY"}).
    .replace(
      /((?:"|')?(?:[a-z0-9_-]*?(?:token|password|passwd|secret|api[_-]?key|private[_-]?key|passphrase|credential)[a-z0-9_-]*)(?:"|')?\s*[:=]\s*)(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')/gi,
      '$1"[REDACTED]"',
    )
    // Unquoted key=value or key: value secret fields.
    .replace(
      /(\b(?:[a-z0-9_-]*?(?:token|password|passwd|secret|api[_-]?key|private[_-]?key|passphrase|credential)[a-z0-9_-]*)\s*[:=]\s*)[^\s,;'"}\]]+/gi,
      "$1[REDACTED]",
    );
}

const VALID_ERROR_KINDS = new Set(["import-snapshot", "ts-server", "rs-server", "backup", "command"]);

/**
 * Classifies arbitrary subprocess stderr into a closed set of static error categories.
 * Never copies, slices, or interpolates any bytes from `rawStderr` into the returned values.
 */
export function classifyStderr(rawStderr) {
  const s = String(rawStderr ?? "");
  if (!s.trim()) {
    return { category: "no_stderr", hint: "process exited without stderr output" };
  }
  if (/already exists|destination exists|dest.*exists/i.test(s)) {
    return { category: "destination_exists", hint: "destination home already exists" };
  }
  if (/overlapping|aliased/i.test(s)) {
    return { category: "overlapping_paths", hint: "source and destination paths overlap" };
  }
  if (/not a supported|missing required|appears to be a ppm-rs\.db|schema/i.test(s)) {
    return { category: "invalid_source_schema", hint: "source database schema is incompatible" };
  }
  if (/account\.key|decrypt|cipher|gcm/i.test(s)) {
    return { category: "key_or_decrypt_error", hint: "encryption key missing or secret decryption failed" };
  }
  if (/foreign[_ ]key/i.test(s)) {
    return { category: "foreign_key_error", hint: "foreign key integrity check failed" };
  }
  if (/sqlite|SQLITE_|database is locked|disk i\/o/i.test(s)) {
    return { category: "sqlite_error", hint: "SQLite read/write error" };
  }
  if (/EACCES|EPERM|permission denied|read-only file system/i.test(s)) {
    return { category: "permission_denied", hint: "filesystem permission or read-only mount error" };
  }
  if (/EADDRINUSE|address already in use/i.test(s)) {
    return { category: "port_in_use", hint: "listener port already in use" };
  }
  if (/bwrap:|setting up uid map|namespace/i.test(s)) {
    return { category: "sandbox_error", hint: "bwrap sandbox setup failed" };
  }
  if (/unknown.*argument|usage:|requires a (path|directory)/i.test(s)) {
    return { category: "invalid_arguments", hint: "CLI argument validation failed" };
  }
  if (/ENOENT|no such file or directory/i.test(s)) {
    return { category: "missing_file", hint: "required file or binary not found" };
  }
  return { category: "unknown_error", hint: "unclassified subprocess failure (raw stderr suppressed)" };
}

export function formatErrorCategory(kind, exitCode, rawStderr) {
  const safeKind = VALID_ERROR_KINDS.has(kind) ? kind : "command";
  const parsedCode = Number.isInteger(Number(exitCode)) && String(exitCode ?? "").trim() !== ""
    ? String(Number(exitCode))
    : "unknown";
  const { category, hint } = classifyStderr(rawStderr);
  return `ERROR: ${safeKind} failed (category=${category}, exit=${parsedCode}): ${hint}`;
}

function classifyFetchError(err) {
  const name = String(err?.name ?? "");
  const code = String(err?.code ?? "");
  const msg = String(err?.message ?? "");
  if (name === "TimeoutError" || /timed? ?out|abort/i.test(msg)) return "timeout";
  if (code === "ECONNREFUSED" || /ECONNREFUSED|refused/i.test(msg)) return "connection_refused";
  if (code === "ECONNRESET" || /ECONNRESET|reset/i.test(msg)) return "connection_reset";
  return "network_error";
}

function safeStr(val, max = 140) {
  const s = scrubString(typeof val === "string" ? val : JSON.stringify(val));
  return s.length > max ? `${s.slice(0, max)}...` : s;
}

export function isPlainObject(v) {
  return Boolean(v) && typeof v === "object" && !Array.isArray(v);
}

/**
 * Validates that an HTTP response is a successful authenticated PPM API response
 * (`HTTP 200` + `{ ok: true, data }` JSON envelope) AND that `data` matches the
 * caller's expected shape before any cross-side equality comparison is allowed.
 */
export function requireOk(resp, validate) {
  if (!resp) return { valid: false, error: "no response" };
  if (resp.status !== 200) {
    return { valid: false, error: resp.status ? `HTTP ${resp.status}` : `fetch error (${safeStr(resp.error ?? "unknown", 60)})` };
  }
  if (!isPlainObject(resp.json) || resp.json.ok !== true) {
    return { valid: false, error: "invalid envelope (expected {ok:true})" };
  }
  const res = validate(resp.json.data);
  if (!res || !res.ok) {
    return { valid: false, error: `invalid shape (${res?.reason ?? "unexpected data"})` };
  }
  return { valid: true, value: res.value };
}

export function firstDiff(a, b, path = "") {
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

/**
 * Compares two required sides. Never passes if either side failed HTTP 200 / `{ok:true}`
 * or failed shape validation (e.g., identical 500s or identical malformed 200s are DIFF).
 */
export function compareRequired(tsCheck, rsCheck, summaryFn, okDetails) {
  if (!tsCheck.valid || !rsCheck.valid) {
    return {
      pass: false,
      ts: tsCheck.valid ? summaryFn(tsCheck.value) : tsCheck.error,
      rs: rsCheck.valid ? summaryFn(rsCheck.value) : rsCheck.error,
      details: `invalid response: ts=${tsCheck.valid ? "ok" : tsCheck.error}, rs=${rsCheck.valid ? "ok" : rsCheck.error}`,
    };
  }
  const d = firstDiff(tsCheck.value, rsCheck.value);
  return {
    pass: !d,
    ts: summaryFn(tsCheck.value),
    rs: summaryFn(rsCheck.value),
    details: d ? d : okDetails(tsCheck.value, rsCheck.value),
  };
}

export function combineChecks(namedChecks) {
  const errors = [];
  const value = {};
  for (const [name, chk] of Object.entries(namedChecks)) {
    if (!chk.valid) errors.push(`${name}:${chk.error}`);
    else value[name] = chk.value;
  }
  if (errors.length > 0) return { valid: false, error: errors.slice(0, 3).join(", ") };
  return { valid: true, value };
}

function arrayOrField(data, field) {
  if (Array.isArray(data)) return { ok: true, value: data };
  if (isPlainObject(data) && Array.isArray(data[field])) return { ok: true, value: data[field] };
  return { ok: false, reason: `expected array or {${field}:[]}` };
}

export function makeMaskers(homes) {
  const prefixes = homes.filter(Boolean);
  const maskPathStr = (str) => {
    if (typeof str !== "string") return str;
    let out = str;
    for (const p of prefixes) out = out.split(p).join("@PPM_HOME");
    return out;
  };
  const maskPathsDeep = (val) => {
    if (typeof val === "string") return maskPathStr(val);
    if (Array.isArray(val)) return val.map(maskPathsDeep);
    if (isPlainObject(val)) {
      const out = {};
      for (const [k, v] of Object.entries(val)) out[k] = maskPathsDeep(v);
      return out;
    }
    return val;
  };
  return { maskPathStr, maskPathsDeep };
}

function urlOrigin(raw) {
  if (typeof raw !== "string" || !raw) return null;
  try {
    const u = new URL(raw);
    return `${u.protocol}//${u.host}${u.pathname}`;
  } catch {
    return "[non-url]";
  }
}

/**
 * Pure row extractors shared by the live comparison run and regression tests.
 */
export function buildExtractors({ maskPathStr, maskPathsDeep }) {
  const isBootSweptAnswer = (ans, floorMs) => {
    if (!isPlainObject(ans)) return false;
    const keys = Object.keys(ans).sort();
    if (keys.length !== 4 || keys[0] !== "at" || keys[1] !== "by" || keys[2] !== "channel" || keys[3] !== "note") {
      return false;
    }
    return (
      ans.by === "ppm" &&
      ans.channel === "ppm" &&
      ans.note === "No longer waiting" &&
      Number.isInteger(ans.at) &&
      ans.at >= floorMs
    );
  };

  const extractCardRow = (c, bootSweep) => {
    const swept =
      bootSweep &&
      bootSweep.openRequestCardIds?.has(c?.id) &&
      c?.status === "gone" &&
      Number.isInteger(c?.updatedAt) &&
      c.updatedAt >= bootSweep.bootFloorMs &&
      isBootSweptAnswer(c?.answer, bootSweep.bootFloorMs);
    const normAnswer = swept ? { ...c.answer, at: "<boot-swept>" } : (c?.answer ?? null);
    return {
      id: c?.id ?? null,
      kind: c?.kind ?? null,
      status: c?.status ?? null,
      projectName: c?.projectName ?? null,
      sessionId: c?.sessionId ?? null,
      outbound: c?.outbound ?? null,
      okOffered: Boolean(c?.okOffered),
      createdAt: c?.createdAt ?? null,
      updatedAt: swept ? "<boot-swept>" : (c?.updatedAt ?? null),
      titleSha: sha16(c?.title ?? ""),
      bodySha: sha16(c?.body ?? ""),
      payloadSha: hashValue(maskPathsDeep(c?.payload ?? null)),
      answerSha: hashValue(normAnswer),
    };
  };

  return {
    projects: (resp) =>
      requireOk(resp, (data) => {
        if (!Array.isArray(data)) return { ok: false, reason: "expected array" };
        return {
          ok: true,
          value: data
            .map((p) => ({
              name: p?.name ?? null,
              path: maskPathStr(p?.path ?? null),
              color: p?.color ?? null,
              tags: Array.isArray(p?.tags) ? [...p.tags].sort() : [],
            }))
            .sort((a, b) => String(a.name).localeCompare(String(b.name))),
        };
      }),

    claudeAccounts: (listResp, setResp) =>
      combineChecks({
        accounts: requireOk(listResp, (data) => {
          const arr = arrayOrField(data, "accounts");
          if (!arr.ok) return arr;
          return {
            ok: true,
            value: arr.value
              .map((a) => ({
                id: a?.id ?? null,
                label: a?.label ?? a?.name ?? null,
                email: a?.email ?? null,
                status: a?.status ?? null,
                planType: a?.planType ?? a?.plan_type ?? null,
                priority: a?.priority ?? null,
                cooldownUntil: a?.cooldownUntil ?? a?.cooldown_until ?? null,
              }))
              .sort((x, y) => String(x.id).localeCompare(String(y.id))),
          };
        }),
        settings: requireOk(setResp, (data) => {
          if (!isPlainObject(data)) return { ok: false, reason: "expected settings object" };
          return {
            ok: true,
            value: {
              strategy: data.strategy ?? null,
              maxRetry: data.maxRetry ?? null,
              cooldownEnabled: Boolean(data.cooldownEnabled),
              activeCount: data.activeCount ?? null,
            },
          };
        }),
      }),

    codexAccounts: (resp) =>
      requireOk(resp, (data) => {
        const arr = arrayOrField(data, "accounts");
        if (!arr.ok) return arr;
        return {
          ok: true,
          value: {
            strategy: isPlainObject(data) ? data.strategy ?? null : null,
            accounts: arr.value
              .map((a) => ({
                id: a?.id ?? null,
                label: a?.label ?? a?.name ?? null,
                email: a?.email ?? null,
                status: a?.status ?? null,
                planType: a?.planType ?? a?.plan_type ?? null,
                authMode: a?.authMode ?? a?.auth_mode ?? null,
                signedOut: Boolean(a?.signedOut),
              }))
              .sort((x, y) => String(x.id).localeCompare(String(y.id))),
          },
        };
      }),

    antigravityAccounts: (resp) =>
      requireOk(resp, (data) => {
        const arr = arrayOrField(data, "accounts");
        if (!arr.ok) return arr;
        return {
          ok: true,
          value: {
            strategy: isPlainObject(data) ? data.strategy ?? null : null,
            accounts: arr.value
              .map((a) => ({
                id: a?.id ?? null,
                label: a?.label ?? null,
                email: a?.email ?? null,
                planType: a?.planType ?? null,
                status: a?.status ?? null,
                home: maskPathStr(a?.home ?? null),
              }))
              .sort((x, y) => String(x.id).localeCompare(String(y.id))),
          },
        };
      }),

    schedules: (resp) =>
      requireOk(resp, (data) => {
        const arr = arrayOrField(data, "schedules");
        if (!arr.ok) return arr;
        return {
          ok: true,
          value: arr.value
            .map((s) => {
              const inputs = Array.isArray(s?.inputs)
                ? s.inputs.map((inp) => ({
                    key: inp?.key ?? null,
                    type: inp?.type ?? null,
                    required: Boolean(inp?.required),
                  }))
                : [];
              return {
                id: s?.id ?? null,
                name: s?.name ?? null,
                kind: s?.kind ?? null,
                project: s?.project ?? s?.projectName ?? null,
                cron: s?.cron ?? null,
                timezone: s?.timezone ?? null,
                mode: s?.mode ?? null,
                enabled: Boolean(s?.enabled),
                recurring: s?.recurring === undefined ? null : Boolean(s.recurring),
                sessionId: s?.sessionId ?? s?.ownerSessionId ?? s?.owner?.sessionId ?? null,
                permissionMode: s?.permissionMode ?? null,
                timeoutMinutes: s?.timeoutMinutes ?? null,
                promptSha: s?.prompt != null ? sha16(maskPathStr(s.prompt)) : null,
                scriptSha: s?.script != null ? sha16(maskPathStr(s.script)) : null,
                inputs,
              };
            })
            .sort((x, y) => Number(x.id ?? 0) - Number(y.id ?? 0)),
        };
      }),

    tasks: (projResp, listResp) =>
      combineChecks({
        projects: requireOk(projResp, (data) => {
          const arr = arrayOrField(data, "projects");
          if (!arr.ok) return arr;
          return {
            ok: true,
            value: arr.value
              .map((p) => ({
                project: p?.project ?? p?.name ?? null,
                enabled: Boolean(p?.enabled),
                statusCount: Array.isArray(p?.statuses) ? p.statuses.length : null,
                memberCount: Array.isArray(p?.members) ? p.members.length : null,
                fieldCount: Array.isArray(p?.fields) ? p.fields.length : null,
              }))
              .sort((x, y) => String(x.project).localeCompare(String(y.project))),
          };
        }),
        tasks: requireOk(listResp, (data) => {
          const arr = arrayOrField(data, "tasks");
          if (!arr.ok) return arr;
          return {
            ok: true,
            value: arr.value
              .map((t) => ({
                id: t?.id ?? null,
                number: t?.number ?? null,
                project: t?.project ?? t?.projectName ?? null,
                titleSha: sha16(t?.title ?? ""),
                statusId: t?.statusId ?? null,
                baseGroup: t?.baseGroup ?? null,
                urgency: t?.urgency ?? null,
                effectiveUrgency: t?.effectiveUrgency ?? null,
                importance: t?.importance ?? null,
                assigneeId: t?.assigneeId ?? t?.assignee?.id ?? null,
                tags: Array.isArray(t?.tags) ? [...t.tags].sort() : [],
                snoozedUntil: t?.snoozedUntil ?? t?.snooze?.until ?? null,
                revision: t?.revision ?? null,
              }))
              .sort((x, y) => String(x.id).localeCompare(String(y.id))),
          };
        }),
      }),

    journalSettings: (resp) =>
      requireOk(resp, (data) =>
        isPlainObject(data) ? { ok: true, value: data } : { ok: false, reason: "expected settings object" },
      ),

    journalDays: (resp) =>
      requireOk(resp, (data) => {
        const arr = arrayOrField(data, "days");
        if (!arr.ok) return arr;
        return {
          ok: true,
          value: arr.value.map((d) => ({
            day: typeof d === "string" ? d : d?.day ?? null,
            projects: Array.isArray(d?.projects) ? [...d.projects].sort() : undefined,
          })),
        };
      }),

    journalDay: (resp) =>
      requireOk(resp, (data) => {
        if (!isPlainObject(data) || !Array.isArray(data.pages)) {
          return { ok: false, reason: "expected {summary, pages:[]}" };
        }
        const sum = data.summary;
        return {
          ok: true,
          value: {
            summary: sum
              ? { revision: sum.revision ?? 0, bodyLen: (sum.body ?? "").length, bodySha: sha16(sum.body ?? "") }
              : null,
            pages: data.pages
              .map((p) => ({
                project: p?.project ?? null,
                revision: p?.revision ?? 0,
                bodyLen: (p?.body ?? "").length,
                bodySha: sha16(p?.body ?? ""),
              }))
              .sort((x, y) => String(x.project).localeCompare(String(y.project))),
          },
        };
      }),

    org: (resp) =>
      requireOk(resp, (data) => {
        if (!isPlainObject(data)) return { ok: false, reason: "expected org object" };
        const clean = maskPathsDeep(data);
        const projects = Array.isArray(clean.projects)
          ? clean.projects
              .map((p) => ({
                projectName: p?.projectName ?? p?.name ?? null,
                managerId: p?.manager?.sessionId ?? null,
                departmentCount: Array.isArray(p?.departments) ? p.departments.length : 0,
                memberCount: Array.isArray(p?.members) ? p.members.length : 0,
              }))
              .sort((a, b) => String(a.projectName).localeCompare(String(b.projectName)))
          : null;
        return {
          ok: true,
          value: {
            enabled: Boolean(clean.enabled ?? clean.org?.enabled),
            assistantMain: clean.assistant?.sessionId ?? null,
            projects,
          },
        };
      }),

    orgLayer: (resp) =>
      requireOk(resp, (data) => {
        if (!isPlainObject(data)) return { ok: false, reason: "expected layer object" };
        const l = data.detail?.layer ?? data.layer ?? data;
        if (!isPlainObject(l)) return { ok: false, reason: "expected layer payload" };
        // A held change travels in `held: { hash, proposed, added, removed }` (`layerView`), never as
        // `pendingHash` / `proposed` on the layer; both are null when nothing is held.
        const held = isPlainObject(l.held) ? l.held : null;
        return {
          ok: true,
          value: {
            lines: l.lines ?? null,
            pendingHash: held?.hash ?? null,
            approvedSha: l.approved != null ? sha16(l.approved) : null,
            acceptedSha: l.accepted != null ? sha16(l.accepted) : null,
            proposedSha: held?.proposed != null ? sha16(held.proposed) : null,
          },
        };
      }),

    orgMerged: (resp) =>
      requireOk(resp, (data) => {
        if (!isPlainObject(data)) return { ok: false, reason: "expected merged object" };
        const v = data.view ?? data;
        if (!isPlainObject(v)) return { ok: false, reason: "expected merged view" };
        return {
          ok: true,
          value: {
            lines: v.lines ?? null,
            bytes: v.bytes ?? null,
            textSha: sha16(v.text ?? ""),
          },
        };
      }),

    managers: (resp) =>
      requireOk(resp, (data) => {
        const arr = arrayOrField(data, "managers");
        if (!arr.ok) return arr;
        return {
          ok: true,
          value: arr.value
            .map((m) => ({
              projectName: m?.projectName ?? m?.project ?? null,
              projectKey: maskPathStr(m?.projectKey ?? null),
              sessionId: m?.sessionId ?? null,
              provider: m?.provider ?? m?.providerId ?? null,
              enabled: m?.enabled === undefined ? null : Boolean(m.enabled),
            }))
            .sort((x, y) => String(x.projectName).localeCompare(String(y.projectName))),
        };
      }),

    managerRules: (resp) =>
      requireOk(resp, (data) => {
        if (!isPlainObject(data)) return { ok: false, reason: "expected rules object" };
        return {
          ok: true,
          value: {
            pendingHash: data.pendingHash ?? null,
            approvedAt: data.approvedAt ?? null,
            approvedSha: data.approved != null ? sha16(data.approved) : null,
            acceptedSha: data.accepted != null ? sha16(data.accepted) : null,
            proposedSha: data.proposed != null ? sha16(data.proposed) : null,
          },
        };
      }),

    assistantCardList: (resp) =>
      requireOk(resp, (data) => {
        const arr = arrayOrField(data, "cards");
        if (!arr.ok) return arr;
        return {
          ok: true,
          value: arr.value.map((c) => ({
            id: c?.id ?? null,
            kind: c?.kind ?? null,
            status: c?.status ?? null,
            projectName: c?.projectName ?? null,
            sessionId: c?.sessionId ?? null,
            outbound: c?.outbound ?? null,
            okOffered: Boolean(c?.okOffered),
            createdAt: c?.createdAt ?? null,
            updatedAt: c?.updatedAt ?? null,
            titleSha: sha16(c?.title ?? ""),
            bodySha: sha16(c?.body ?? ""),
            payloadSha: hashValue(maskPathsDeep(c?.payload ?? null)),
            answerSha: hashValue(c?.answer ?? null),
          })),
        };
      }),

    assistantCardsBundle: (cardsResp, openResp, waitingResp, mainResp, settingsResp, bootSweep = null) =>
      combineChecks({
        cards: requireOk(cardsResp, (data) => {
          const arr = arrayOrField(data, "cards");
          if (!arr.ok) return arr;
          return {
            ok: true,
            value: arr.value.map((c) => extractCardRow(c, bootSweep)),
          };
        }),
        open: requireOk(openResp, (data) => {
          const arr = arrayOrField(data, "cards");
          if (!arr.ok) return arr;
          return {
            ok: true,
            value: arr.value.map((c) => extractCardRow(c, bootSweep)),
          };
        }),
        waiting: requireOk(waitingResp, (data) =>
          isPlainObject(data) ? { ok: true, value: data } : { ok: false, reason: "expected waiting object" },
        ),
        mainSession: requireOk(mainResp, (data) =>
          isPlainObject(data) ? { ok: true, value: data } : { ok: false, reason: "expected mainSession object" },
        ),
        settingsHash: requireOk(settingsResp, (data) =>
          isPlainObject(data)
            ? { ok: true, value: hashValue(maskPathsDeep(data)) }
            : { ok: false, reason: "expected settings object" },
        ),
      }),

    assistantNotes: (resp) =>
      requireOk(resp, (data) => {
        if (!isPlainObject(data) || !Array.isArray(data.notes)) {
          return { ok: false, reason: "expected {notes:[]}" };
        }
        return {
          ok: true,
          value: {
            used: data.used ?? null,
            cap: data.cap ?? null,
            notes: data.notes.map((n) => ({
              id: n?.id ?? null,
              source: n?.source ?? null,
              unverified: Boolean(n?.unverified),
              createdAt: n?.createdAt ?? null,
              updatedAt: n?.updatedAt ?? null,
              textLen: (n?.text ?? "").length,
              textSha: sha16(n?.text ?? ""),
            })),
          },
        };
      }),

    notificationsBundle: ({ nSet, nPush, nNtfy, nFcm, nTg, sTg, sClaw, sClawPaired }) =>
      combineChecks({
        settings: requireOk(nSet, (d) =>
          isPlainObject(d)
            ? {
                ok: true,
                value: {
                  delay_seconds: d.delay_seconds ?? d.delaySeconds ?? null,
                  telegram: Boolean(d.telegram),
                  ntfy: Boolean(d.ntfy),
                  events: d.events ?? null,
                },
              }
            : { ok: false, reason: "expected object" },
        ),
        push: requireOk(nPush, (d) =>
          isPlainObject(d)
            ? {
                ok: true,
                value: {
                  configured: Boolean(d.configured ?? d.vapidPublicKey ?? d.publicKey),
                  count: Array.isArray(d.subscriptions) ? d.subscriptions.length : Number(d.count ?? 0),
                },
              }
            : { ok: false, reason: "expected object" },
        ),
        ntfy: requireOk(nNtfy, (d) =>
          isPlainObject(d)
            ? { ok: true, value: { enabled: Boolean(d.enabled), configured: Boolean(d.configured ?? d.topic) } }
            : { ok: false, reason: "expected object" },
        ),
        fcm: requireOk(nFcm, (d) =>
          isPlainObject(d)
            ? { ok: true, value: { configured: Boolean(d.configured ?? d.enabled) } }
            : { ok: false, reason: "expected object" },
        ),
        notifyTelegram: requireOk(nTg, (d) =>
          isPlainObject(d)
            ? {
                ok: true,
                value: {
                  configured: Boolean(d.configured ?? d.hasToken),
                  chatCount: Array.isArray(d.chats) ? d.chats.length : 0,
                },
              }
            : { ok: false, reason: "expected object" },
        ),
        settingsTelegram: requireOk(sTg, (d) =>
          isPlainObject(d)
            ? { ok: true, value: { configured: Boolean(d.configured ?? d.hasToken), enabled: Boolean(d.enabled) } }
            : { ok: false, reason: "expected object" },
        ),
        clawbot: requireOk(sClaw, (d) =>
          isPlainObject(d)
            ? {
                ok: true,
                value: {
                  enabled: Boolean(d.enabled),
                  configured: Boolean(d.configured ?? d.hasToken ?? d.bot_token),
                },
              }
            : { ok: false, reason: "expected object" },
        ),
        clawbotPairedCount: requireOk(sClawPaired, (d) => {
          const arr = arrayOrField(d, "chats");
          if (!arr.ok) return arr;
          return { ok: true, value: arr.value.length };
        }),
      }),

    dbConnections: (resp) =>
      requireOk(resp, (data) => {
        if (!Array.isArray(data)) return { ok: false, reason: "expected array" };
        return {
          ok: true,
          value: data
            .map((c) => ({
              id: c?.id ?? null,
              name: c?.name ?? null,
              type: c?.type ?? null,
              group_name: c?.group_name ?? null,
              color: c?.color ?? null,
              readonly: Boolean(c?.readonly),
              ai_access: Boolean(c?.ai_access),
              sort_order: c?.sort_order ?? null,
              password_mode: c?.password_mode ?? null,
              single_database: Boolean(c?.single_database),
              default_database: c?.default_database ?? null,
              allowed_databases: Array.isArray(c?.allowed_databases) ? [...c.allowed_databases].sort() : [],
              allowed_databases_regex: c?.allowed_databases_regex ?? null,
              serverMeta: scrubString(maskPathStr(c?.server ?? "")),
            }))
            .sort((x, y) => Number(x.sort_order ?? 0) - Number(y.sort_order ?? 0) || String(x.name).localeCompare(String(y.name))),
        };
      }),

    mcpServers: (resp) =>
      requireOk(resp, (data) => {
        let list = null;
        if (Array.isArray(data)) list = data;
        else if (isPlainObject(data) && Array.isArray(data.servers)) list = data.servers;
        else if (isPlainObject(data)) list = Object.entries(data).map(([name, cfg]) => ({ name, config: cfg }));
        else return { ok: false, reason: "expected array or server map" };
        return {
          ok: true,
          value: list
            .map((item) => {
              const cfg = isPlainObject(item?.config) ? item.config : isPlainObject(item) ? item : {};
              return {
                name: item?.name ?? null,
                transport: item?.transport ?? cfg.type ?? "stdio",
                command: cfg.command ?? null,
                argsCount: Array.isArray(cfg.args) ? cfg.args.length : 0,
                urlOrigin: urlOrigin(cfg.url),
                envKeys: isPlainObject(cfg.env) ? Object.keys(cfg.env).sort() : [],
                headerKeys: isPlainObject(cfg.headers) ? Object.keys(cfg.headers).sort() : [],
              };
            })
            .sort((x, y) => String(x.name).localeCompare(String(y.name))),
        };
      }),

    vault: (statResp, itemsResp) =>
      combineChecks({
        tiers: requireOk(statResp, (data) => {
          if (!isPlainObject(data) || !isPlainObject(data.tiers)) {
            return { ok: false, reason: "expected {tiers:{}}" };
          }
          return {
            ok: true,
            value: Object.fromEntries(
              Object.entries(data.tiers)
                .sort(([a], [b]) => a.localeCompare(b))
                .map(([tier, info]) => [
                  tier,
                  {
                    enabled: Boolean(info?.enabled),
                    unlocked: Boolean(info?.unlocked),
                    count: Number(info?.count ?? info?.itemCount ?? 0),
                  },
                ]),
            ),
          };
        }),
        items: requireOk(itemsResp, (data) => {
          const arr = arrayOrField(data, "items");
          if (!arr.ok) return arr;
          return {
            ok: true,
            value: arr.value
              .map((it) => ({
                id: it?.id ?? null,
                tier: it?.tier ?? null,
                name: it?.name ?? null,
                kind: it?.kind ?? null,
                fileCount: Array.isArray(it?.files) ? it.files.length : Number(it?.fileCount ?? 0),
              }))
              .sort((x, y) => String(x.id).localeCompare(String(y.id))),
          };
        }),
      }),
  };
}

/**
 * Exhausts paginated `/chat/sessions` responses for one side/project.
 * Fails closed (`{ error }`) on any HTTP/shape error, truncation at `maxPages` while
 * `hasMore` is still true, or no progress (empty page or zero new IDs while `hasMore` is true).
 */
export async function fetchAllSessions(fetchPage, { limit = 200, maxPages = 10_000 } = {}) {
  const out = [];
  const seen = new Set();
  let offset = 0;
  let exhausted = false;
  for (let page = 0; page < maxPages; page++) {
    const resp = await fetchPage(limit, offset);
    const chk = requireOk(resp, (data) => {
      if (!isPlainObject(data) || !Array.isArray(data.sessions) || typeof data.hasMore !== "boolean") {
        return { ok: false, reason: "expected {sessions:[], hasMore:boolean}" };
      }
      return { ok: true, value: { list: data.sessions, hasMore: data.hasMore } };
    });
    if (!chk.valid) return { error: chk.error };
    const { list, hasMore } = chk.value;
    let added = 0;
    for (const s of list) {
      const id = s?.id ?? null;
      if (id && seen.has(id)) continue;
      if (id) seen.add(id);
      added++;
      out.push({
        id,
        title: s?.title ?? null,
        pinned: Boolean(s?.isPinned ?? s?.pinned),
        providerId: s?.providerId ?? s?.provider ?? "claude",
        archive: s?.archive ?? (s?.archived ? "archived" : null),
      });
    }
    if (!hasMore) {
      exhausted = true;
      break;
    }
    if (list.length === 0) {
      return { error: `incomplete pagination (empty page at offset=${offset} while hasMore=true)` };
    }
    if (added === 0) {
      return { error: `incomplete pagination (no progress at offset=${offset} while hasMore=true)` };
    }
    offset += limit;
  }
  if (!exhausted) {
    return { error: `incomplete pagination (truncated after ${maxPages} pages while hasMore=true)` };
  }
  return { items: out.sort((x, y) => String(x.id).localeCompare(String(y.id))) };
}

export async function compareChatSessions({ targets, fetchPage, limit = 200, maxPages = 10_000 }) {
  let tsTotal = 0;
  let rsTotal = 0;
  let overlapTotal = 0;
  let overlapTitleDiffs = 0;
  let overlapPinDiffs = 0;
  let tsPinnedTotal = 0;
  let tsPinnedMatched = 0;
  let hadErrors = false;
  const provCount = { ts: {}, rs: {} };
  const diffs = [];

  const fmtProv = (m) =>
    Object.entries(m)
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([k, v]) => `${k}:${v}`)
      .join(",");

  const perProject = [];
  for (const name of targets) {
    const [aRes, bRes] = await Promise.all([
      fetchAllSessions((lim, off) => fetchPage("ts", name, lim, off), { limit, maxPages }),
      fetchAllSessions((lim, off) => fetchPage("rs", name, lim, off), { limit, maxPages }),
    ]);
    if (aRes.error || bRes.error) {
      hadErrors = true;
      diffs.push(`${name}(ts=${aRes.error ?? "ok"} rs=${bRes.error ?? "ok"})`);
      perProject.push({ project: name, error: { ts: aRes.error ?? null, rs: bRes.error ?? null } });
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
    const missProv = {};
    const extraProv = {};
    for (const [id, x] of aMap) {
      if (x.pinned) tsPinnedTotal++;
      const y = bMap.get(id);
      if (!y) {
        missingRs++;
        missProv[x.providerId] = (missProv[x.providerId] ?? 0) + 1;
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
    for (const [id, y] of bMap) {
      if (!aMap.has(id)) {
        extraRs++;
        extraProv[y.providerId] = (extraProv[y.providerId] ?? 0) + 1;
      }
    }
    const projEntry = {
      project: name,
      ts: a.length,
      rs: b.length,
      missingRs,
      extraRs,
      titleDiff,
      pinDiff,
      otherDiff,
      missProv,
      extraProv,
    };
    perProject.push(projEntry);
    if (missingRs || extraRs || titleDiff || pinDiff || otherDiff) {
      const missStr = missingRs ? `${missingRs}[${fmtProv(missProv)}]` : "0";
      const extraStr = extraRs ? `${extraRs}[${fmtProv(extraProv)}]` : "0";
      const otherPart = otherDiff ? ` other=${otherDiff}` : "";
      diffs.push(
        `${name}(ts=${a.length} rs=${b.length} miss=${missStr} extra=${extraStr} title=${titleDiff} pin=${pinDiff}${otherPart})`,
      );
    }
  }

  return {
    sessionsRow: {
      pass: !hadErrors && diffs.length === 0,
      ts: `${tsTotal}/${targets.length}p`,
      rs: `${rsTotal}/${targets.length}p`,
      details:
        !hadErrors && diffs.length === 0
          ? `all ${targets.length} projects match (${fmtProv(provCount.ts)})`
          : `mismatched=${diffs.length}/${targets.length}p prov ts[${fmtProv(provCount.ts)}] rs[${fmtProv(provCount.rs)}]; ${diffs.join("; ")}`,
    },
    titlesPinsRow: {
      pass: !hadErrors && overlapTitleDiffs === 0 && overlapPinDiffs === 0 && tsPinnedMatched === tsPinnedTotal,
      ts: `pins=${tsPinnedTotal}`,
      rs: `ovl=${overlapTotal}`,
      details: hadErrors
        ? "failed due to session list error"
        : overlapTitleDiffs === 0 && overlapPinDiffs === 0 && tsPinnedMatched === tsPinnedTotal
          ? `0 title diffs, 0 pin diffs across ${overlapTotal} overlapping sessions (${tsPinnedMatched}/${tsPinnedTotal} pins preserved)`
          : `titleDiff=${overlapTitleDiffs} pinDiff=${overlapPinDiffs} pinsMatched=${tsPinnedMatched}/${tsPinnedTotal}`,
    },
    tsTotal,
    rsTotal,
    hadErrors,
    diffs,
    perProject,
  };
}

/**
 * Compares `/api/org` and `/api/org/rules/*`, with explicit handling for the cold-start drop of a TS before
 * 62e0cb35c (`config.service.ts` `assembleConfig` loaded a stored row only when `key in DEFAULT_CONFIG`, and
 * `agent_org` is not in it, so `isOrgEnabled()` was false after every start and the rule routes answered 409
 * although the row said on). The decision (card 464d8a96) is to keep the stored switch: the importer copies
 * `agent_org` and Rust reads it, as a fixed TS does. In that case Rust must read the chart as on with every rule
 * route open, and what is stored must have crossed byte for byte: the managers, the global layer and every project
 * layer, hashed as the route would show them (`hashOrgRuleRow`) from the backup and from the imported Rust home
 * before either server started. A fixed TS reads the row too and goes through the ordinary comparison.
 */
export function compareOrgRules({
  preBootTsOrg,
  preBootRsOrg,
  aOrg,
  bOrg,
  tsRules = {},
  rsRules = {},
  tsRuleHttpStatuses = [],
  rsRuleHttpStatuses = [],
}) {
  const fmtOrg = (v) =>
    `${v.org.enabled ? "on" : "off"}(${Array.isArray(v.org.projects) ? v.org.projects.filter((p) => p.managerId).length : 0}mgr)`;
  const tsCombined = combineChecks({ org: aOrg, ...tsRules });
  const rsCombined = combineChecks({ org: bOrg, ...rsRules });
  const all409 = (list) => list.length > 0 && list.every((st) => st === 409);

  const tsDroppedPersistedOrg =
    preBootTsOrg?.enabled === true && aOrg.valid && aOrg.value.enabled === false && all409(tsRuleHttpStatuses);

  if (tsDroppedPersistedOrg) {
    const fail = (why) => ({
      pass: false,
      ts: "off(409)",
      rs: rsCombined.valid ? fmtOrg(rsCombined.value) : rsCombined.reason,
      details: "TS dropped the stored agent_org on start; Rust must keep it on with the same stored rules: " + why,
    });
    if (!rsCombined.valid) return fail(rsCombined.reason);
    const mismatch = [];
    if (bOrg.value.enabled !== true) mismatch.push("rs.org.enabled!=true (the stored switch must be read)");
    if (preBootRsOrg?.enabled !== true) mismatch.push("imported rs home does not have agent_org on before boot");
    const all200 = rsRuleHttpStatuses.length > 0 && rsRuleHttpStatuses.every((st) => st === 200);
    if (!all200) {
      mismatch.push("rs rule routes answered " + JSON.stringify(rsRuleHttpStatuses) + ", expected only 200");
    }
    const cmpStr = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
    const canonicalizeManagers = (list) =>
      (Array.isArray(list) ? list : [])
        .map((m) => ({ projectName: m?.projectName ?? null, sessionId: m?.sessionId ?? null }))
        .sort(
          (a, b) =>
            cmpStr(String(a.projectName ?? ""), String(b.projectName ?? "")) ||
            cmpStr(String(a.sessionId ?? ""), String(b.sessionId ?? "")),
        );
    const expectedManagers = canonicalizeManagers(preBootTsOrg.managers);
    const rsManagers = canonicalizeManagers(preBootRsOrg?.managers);
    if (stableJson(rsManagers) !== stableJson(expectedManagers)) {
      mismatch.push("managers " + (firstDiff(expectedManagers, rsManagers) ?? "mismatch"));
    }
    const FIELDS = ["approvedSha", "acceptedSha", "proposedSha", "pendingHash"];
    const nullLayer = { approvedSha: null, acceptedSha: null, proposedSha: null, pendingHash: null };
    const diffLayer = (label, expected, actual) => {
      if (!actual) {
        mismatch.push(label + " missing from the imported home");
        return;
      }
      for (const f of FIELDS) {
        if ((actual[f] ?? null) !== (expected[f] ?? null)) {
          mismatch.push(label + "." + f + " rs=" + (actual[f] ?? null) + " backup=" + (expected[f] ?? null));
        }
      }
    };
    diffLayer("global", preBootTsOrg.globalLayer ?? nullLayer, preBootRsOrg?.globalLayer);
    const expectedLayers = isPlainObject(preBootTsOrg.projectLayers) ? preBootTsOrg.projectLayers : {};
    const actualLayers = isPlainObject(preBootRsOrg?.projectLayers) ? preBootRsOrg.projectLayers : {};
    for (const name of Object.keys(expectedLayers).sort()) diffLayer("projectLayer:" + name, expectedLayers[name], actualLayers[name]);
    for (const name of Object.keys(actualLayers).sort()) {
      if (!(name in expectedLayers)) mismatch.push("projectLayer:" + name + " exists only in the imported home");
    }
    if (mismatch.length === 0) {
      return {
        pass: true,
        ts: "off(409)",
        rs: fmtOrg(rsCombined.value),
        details:
          "agent_org stored on but dropped by TS on start; Rust keeps it on and the stored managers and rule layers are identical to the backup",
      };
    }
    return fail(mismatch.join("; "));
  }

  return compareRequired(
    tsCombined,
    rsCombined,
    fmtOrg,
    () => "org chart, global layer & merged project rules match",
  );
}

// ---- SQLite helpers for pre-boot & token reads ----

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

/**
 * What `GET /api/org/rules/layer` shows of a stored layer, hashed (`76b70b9d1:src/services/org-rules/
 * org-rules.service.ts` `layerView` over `org-rules-compose.ts` `layerInput` and `org-rules-merge.ts`
 * `splitLayer`). `values` is what the layer's reader sees (`{ approved, accepted, proposed, pending_hash }`, or
 * null when nothing is stored). `approved` is that text TRIMMED, `accepted` is the stored text as it is (the
 * approved text when none is stored), and a layer with no row reads as empty text, not as absent. A project
 * with a manager and no approved text is told the manager template instead (`layerInput`; pass it as
 * `managerTemplate`). A held change is shown only when `proposed !== null && pendingHash` (`layerView`): then
 * `pendingHash` is its hash and `proposedSha` hashes its text, else both are null.
 */
export function hashOrgRuleRow(values, managerTemplate = null) {
  let approved = typeof values?.approved === "string" ? values.approved : "";
  let accepted = typeof values?.accepted === "string" ? values.accepted : approved;
  if (managerTemplate !== null && typeof values?.approved !== "string") {
    approved = managerTemplate;
    accepted = typeof values?.accepted === "string" ? values.accepted : managerTemplate;
  }
  const held = typeof values?.proposed === "string" && values.pending_hash ? values : null;
  return {
    approvedSha: sha16(approved.trim()),
    acceptedSha: sha16(accepted),
    proposedSha: held ? sha16(held.proposed) : null,
    pendingHash: held ? held.pending_hash : null,
  };
}

/** `managerRulesTemplate()`: the user's own template (with a final newline) or PPM's built-in one. */
function managerRulesTemplate(assistantSettings) {
  const own = typeof assistantSettings?.manager_template === "string" ? assistantSettings.manager_template : "";
  if (own.trim()) return own.endsWith("\n") ? own : own + "\n";
  return readFileSync(new URL("../../ppm-server/src/assistant/manager-template.md", import.meta.url), "utf8");
}

export function readPreBootSnapshot(db, side) {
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

  const obj = (v) => (isPlainObject(v) ? v : {});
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
    tunnel: { enabled: Boolean(obj(tunnel).enabled) },
    shareHost: { enabled: Boolean(obj(shareHost).enabled) },
    assistant: {
      enabled: obj(assistant).enabled === undefined ? null : Boolean(obj(assistant).enabled),
      restart_news: obj(assistant).restart_news === undefined ? null : Boolean(obj(assistant).restart_news),
      act_on_own: obj(assistant).act_on_own === undefined ? null : Boolean(obj(assistant).act_on_own),
    },
  };

  const agentOrg = obj(readKvJson(db, kv, "agent_org"));
  const hashRuleRow = (r) => hashOrgRuleRow(r);
  const globalRuleRow = tableExists(db, "org_rules")
    ? db
        .query("SELECT approved, accepted, proposed, pending_hash FROM org_rules WHERE scope_kind = 'global' AND scope_id = '*' LIMIT 1")
        .get()
    : null;
  let managers = [];
  if (tableExists(db, "manager_chats") && tableExists(db, "projects")) {
    if (side === "ts" && tableExists(db, "session_metadata")) {
      managers = db
        .query(
          "SELECT p.name AS projectName, coalesce(nullif(sm.migrated_to, ''), m.session_id) AS sessionId \
           FROM manager_chats m JOIN projects p ON p.path = m.project_key \
           LEFT JOIN session_metadata sm ON sm.session_id = m.session_id \
           WHERE m.session_id IS NOT NULL ORDER BY p.name",
        )
        .all()
        .map((r) => ({ projectName: String(r.projectName), sessionId: String(r.sessionId) }));
    } else if (
      side === "rs" &&
      tableExists(db, "codex_sessions") &&
      tableExists(db, "antigravity_sessions") &&
      tableExists(db, "cursor_sessions")
    ) {
      managers = db
        .query(
          "SELECT p.name AS projectName, coalesce(cs.thread_id, ag.acp_id, cur.cli_id, m.session_id) AS sessionId \
           FROM manager_chats m JOIN projects p ON p.path = m.project_key \
           LEFT JOIN codex_sessions cs ON cs.id = m.session_id \
           LEFT JOIN antigravity_sessions ag ON ag.id = m.session_id \
           LEFT JOIN cursor_sessions cur ON cur.id = m.session_id \
           WHERE m.session_id IS NOT NULL ORDER BY p.name",
        )
        .all()
        .map((r) => ({ projectName: String(r.projectName), sessionId: String(r.sessionId) }));
    } else {
      managers = db
        .query(
          "SELECT p.name AS projectName, m.session_id AS sessionId \
           FROM manager_chats m JOIN projects p ON p.path = m.project_key \
           WHERE m.session_id IS NOT NULL ORDER BY p.name",
        )
        .all()
        .map((r) => ({ projectName: String(r.projectName), sessionId: String(r.sessionId) }));
    }
  }
  // A project's layer as its reader sees it while the chart is on (`readProjectRules`): its org_rules row, else the
  // manager's old columns (TS: manager_project_settings, Rust: manager_chats), else nothing, which a project with a
  // manager reads as the template (`layerInput`). Projects with none of the three have no layer to compare.
  const projectLayers = {};
  if (tableExists(db, "projects")) {
    const columnsTable = side === "ts" ? "manager_project_settings" : "manager_chats";
    const hasColumns = tableExists(db, columnsTable);
    const managerKeys = new Set(
      tableExists(db, "manager_chats")
        ? db.query("SELECT project_key FROM manager_chats WHERE session_id IS NOT NULL").all().map((r) => String(r.project_key))
        : [],
    );
    const template = managerRulesTemplate(obj(assistant));
    for (const p of db.query("SELECT name, path FROM projects ORDER BY name").all()) {
      const row = tableExists(db, "org_rules")
        ? db
            .query("SELECT approved, accepted, proposed, pending_hash FROM org_rules WHERE scope_kind = 'project' AND scope_id = ?")
            .get(p.path)
        : null;
      const columns =
        !row && hasColumns
          ? db
              .query(
                "SELECT rules_approved AS approved, rules_accepted AS accepted, rules_proposed AS proposed, rules_pending_hash AS pending_hash FROM " +
                  columnsTable +
                  " WHERE project_key = ?",
              )
              .get(p.path)
          : null;
      const values = row ?? columns;
      const hasManager = managerKeys.has(String(p.path));
      if (!values && !hasManager) continue;
      projectLayers[String(p.name)] = hashOrgRuleRow(values ?? null, hasManager ? template : null);
    }
  }
  const org = {
    enabled: agentOrg.enabled === true,
    globalLayer: hashRuleRow(globalRuleRow),
    managers,
    projectLayers,
  };
  const openRequestCardIds = tableExists(db, "assistant_cards")
    ? db
        .query("SELECT id FROM assistant_cards WHERE status = 'open' AND kind IN ('approval', 'question') ORDER BY id")
        .all()
        .map((r) => String(r.id))
    : [];

  return { schedulesEnabled, assistantWatches, jiraWatchersEnabled, outwardFlags, org, openRequestCardIds };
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
      if (isPlainObject(notif)) {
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
        if (isPlainObject(val)) {
          const next = { ...val, enabled: false };
          if (Object.prototype.hasOwnProperty.call(next, "auto_start")) next.auto_start = false;
          writeKvJson(db, kv, k, next);
        }
      }
      if (readKvJson(db, kv, "web_push_subscriptions") !== undefined) {
        writeKvJson(db, kv, "web_push_subscriptions", []);
      }
      const assistant = readKvJson(db, kv, "assistant");
      if (isPlainObject(assistant)) {
        const next = { ...assistant, restart_news: false, act_on_own: false };
        if (isPlainObject(next.digest)) {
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

async function runCli() {
  const args = parseArgs(process.argv.slice(2));

  if (args.phase === "classify-error" || args.phase === "scrub") {
    const raw = readFileSync(0, "utf8");
    console.log(formatErrorCategory(args.kind ?? "command", args["exit-code"], raw));
    process.exit(0);
  }

  if (args.phase === "pre-boot") {
    const tsDb = new Database(args["ts-db"]);
    const rsDb = new Database(args["rs-db"]);
    try {
      const tsToken = readAuthToken(tsDb, "ts");
      const rsToken = readAuthToken(rsDb, "rs");
      const preBoot = {
        preBootAt: Date.now(),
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
    console.error("Usage: cutover-compare.mjs --phase pre-boot|compare|classify-error ...");
    process.exit(2);
  }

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

  const maskers = makeMaskers([tsHome, rsHome, sourceHome]);
  const ex = buildExtractors(maskers);

  // Read bearer tokens strictly in memory; never log or serialize.
  const tsDbRo = new Database(join(tsHome, "ppm.db"), { readonly: true });
  const rsDbRo = new Database(join(rsHome, "ppm-rs.db"), { readonly: true });
  const tokens = {
    ts: readAuthToken(tsDbRo, "ts"),
    rs: readAuthToken(rsDbRo, "rs"),
  };
  tsDbRo.close();
  rsDbRo.close();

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
      return { status: 0, ok: false, json: null, error: classifyFetchError(e) };
    }
  }

  async function getBoth(path) {
    const [ts, rs] = await Promise.all([apiGet("ts", path), apiGet("rs", path)]);
    return { ts, rs };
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
  function pushCmp(category, cmp) {
    addRow(category, cmp.pass, cmp.ts, cmp.rs, cmp.details);
  }

  // 1. Auth token preservation (and cross-server auth check using TS token on RS)
  {
    const crossCheck = tokens.ts ? await apiGet("rs", "/api/projects", tokens.ts) : { status: 0 };
    const pass = preBoot.authToken.match && crossCheck.status === 200 && crossCheck.json?.ok === true;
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

  // 2. Pre-boot outward flags parity (requires valid pre-boot tables on both sides)
  {
    const checkSide = (side) => {
      if (!Array.isArray(side.schedulesEnabled)) return { valid: false, error: "schedules table missing" };
      if (!Array.isArray(side.jiraWatchersEnabled)) return { valid: false, error: "jira_watchers table missing" };
      if (!isPlainObject(side.outwardFlags)) return { valid: false, error: "outwardFlags missing" };
      return {
        valid: true,
        value: {
          schedulesEnabled: side.schedulesEnabled,
          jiraWatchersEnabled: side.jiraWatchersEnabled,
          outwardFlags: side.outwardFlags,
        },
      };
    };
    pushCmp(
      "preboot-outward-flags",
      compareRequired(
        checkSide(preBoot.ts),
        checkSide(preBoot.rs),
        (v) => `sched=${v.schedulesEnabled.length}`,
        () => "enabled flags & channel config parity before neutralization",
      ),
    );
  }

  // 3. Projects
  const projectsResp = await getBoth("/api/projects");
  const projTs = ex.projects(projectsResp.ts);
  const projRs = ex.projects(projectsResp.rs);
  const projectNames = Array.from(
    new Set([
      ...(projTs.valid ? projTs.value.map((p) => p.name).filter(Boolean) : []),
      ...(projRs.valid ? projRs.value.map((p) => p.name).filter(Boolean) : []),
    ]),
  ).sort();
  pushCmp(
    "projects",
    compareRequired(
      projTs,
      projRs,
      (v) => v.length,
      () => "names, paths, colors, tags match",
    ),
  );

  // 4. Chat session list per project (exhaustively paginated; requires valid HTTP 200 {ok:true} on every project)
  {
    const targets = [...projectNames, "__assistant__"];
    if (!projTs.valid || !projRs.valid) {
      addRow("chat-sessions", false, `0/${targets.length}p`, `0/${targets.length}p`, "skipped: /api/projects invalid");
      addRow("chat-titles-pins", false, "pins=0", "ovl=0", "failed due to session list error");
    } else {
      const cmp = await compareChatSessions({
        targets,
        fetchPage: (side, name, limit, offset) =>
          apiGet(side, `/api/project/${encodeURIComponent(name)}/chat/sessions?limit=${limit}&offset=${offset}`),
      });
      addRow("chat-sessions", cmp.sessionsRow.pass, cmp.sessionsRow.ts, cmp.sessionsRow.rs, cmp.sessionsRow.details);
      addRow(
        "chat-titles-pins",
        cmp.titlesPinsRow.pass,
        cmp.titlesPinsRow.ts,
        cmp.titlesPinsRow.rs,
        cmp.titlesPinsRow.details,
      );
    }
  }

  // 5. Accounts (Claude, Codex, Antigravity — strict non-secret allowlist ONLY)
  {
    const [claude, claudeSettings] = await Promise.all([getBoth("/api/accounts"), getBoth("/api/accounts/settings")]);
    pushCmp(
      "accounts-claude",
      compareRequired(
        ex.claudeAccounts(claude.ts, claudeSettings.ts),
        ex.claudeAccounts(claude.rs, claudeSettings.rs),
        (v) => v.accounts.length,
        () => "metadata & rotation settings match (tokens excluded)",
      ),
    );
  }
  {
    const codex = await getBoth("/api/codex-accounts");
    pushCmp(
      "accounts-codex",
      compareRequired(
        ex.codexAccounts(codex.ts),
        ex.codexAccounts(codex.rs),
        (v) => v.accounts.length,
        () => "metadata & strategy match (tokens excluded)",
      ),
    );
  }
  {
    const agy = await getBoth("/api/antigravity-accounts");
    pushCmp(
      "accounts-antigravity",
      compareRequired(
        ex.antigravityAccounts(agy.ts),
        ex.antigravityAccounts(agy.rs),
        (v) => v.accounts.length,
        () => "metadata & strategy match (tokens excluded)",
      ),
    );
  }

  // 6. Schedules
  {
    const sched = await getBoth("/api/schedules");
    pushCmp(
      "schedules",
      compareRequired(
        ex.schedules(sched.ts),
        ex.schedules(sched.rs),
        (v) => v.length,
        () => "definitions, crons, owners & prompt/script hashes match",
      ),
    );
  }

  // 7. Tasks
  {
    const [tp, tl] = await Promise.all([
      getBoth("/api/tasks/projects"),
      getBoth("/api/tasks?project=all&closed=1&snoozed=1"),
    ]);
    pushCmp(
      "tasks",
      compareRequired(
        ex.tasks(tp.ts, tl.ts),
        ex.tasks(tp.rs, tl.rs),
        (v) => `${v.tasks.length}/${v.projects.length}p`,
        () => "task projects, statuses & all tasks (open/closed/snoozed) match",
      ),
    );
  }

  // 8. Journal
  {
    const [jSet, jDays] = await Promise.all([
      getBoth("/api/journal/settings"),
      getBoth("/api/journal/days?project=all&limit=400"),
    ]);
    const aDays = ex.journalDays(jDays.ts);
    const bDays = ex.journalDays(jDays.rs);
    const sampleDays = Array.from(
      new Set([
        ...(aDays.valid ? aDays.value.slice(0, 10).map((d) => d.day) : []),
        ...(bDays.valid ? bDays.value.slice(0, 10).map((d) => d.day) : []),
      ]),
    )
      .filter(Boolean)
      .slice(0, 10);

    const dayChecks = { ts: {}, rs: {} };
    for (const day of sampleDays) {
      const r = await getBoth(`/api/journal/day/${encodeURIComponent(day)}?project=all`);
      dayChecks.ts[`day:${day}`] = ex.journalDay(r.ts);
      dayChecks.rs[`day:${day}`] = ex.journalDay(r.rs);
    }

    const tsBundle = combineChecks({
      settings: ex.journalSettings(jSet.ts),
      days: aDays,
      ...dayChecks.ts,
    });
    const rsBundle = combineChecks({
      settings: ex.journalSettings(jSet.rs),
      days: bDays,
      ...dayChecks.rs,
    });
    pushCmp(
      "journal",
      compareRequired(
        tsBundle,
        rsBundle,
        (v) => `${v.days.length}d`,
        (v) => `settings, ${v.days.length} days & ${sampleDays.length} recent day hashes match`,
      ),
    );
  }

  // 9. Org & rules
  {
    const org = await getBoth("/api/org");
    const aOrg = ex.org(org.ts);
    const bOrg = ex.org(org.rs);
    const extraTs = {};
    const extraRs = {};
    const tsRuleHttpStatuses = [];
    const rsRuleHttpStatuses = [];
    const rawRsProjects = Array.isArray(projectsResp.rs?.json?.data) ? projectsResp.rs.json.data : [];
    const projectPathByName = new Map(
      rawRsProjects
        .filter((p) => typeof p?.name === "string" && typeof p?.path === "string")
        .map((p) => [p.name, p.path]),
    );
    if ((aOrg.valid && aOrg.value.enabled) || (bOrg.valid && bOrg.value.enabled)) {
      const glob = await getBoth("/api/org/rules/layer?kind=global&id=*");
      tsRuleHttpStatuses.push(glob.ts.status);
      rsRuleHttpStatuses.push(glob.rs.status);
      extraTs.globalLayer = ex.orgLayer(glob.ts);
      extraRs.globalLayer = ex.orgLayer(glob.rs);
      for (const p of projectNames) {
        const m = await getBoth(`/api/org/rules/merged?project=${encodeURIComponent(p)}`);
        tsRuleHttpStatuses.push(m.ts.status);
        rsRuleHttpStatuses.push(m.rs.status);
        extraTs[`merged:${p}`] = ex.orgMerged(m.ts);
        extraRs[`merged:${p}`] = ex.orgMerged(m.rs);
      }
      for (const pName of Object.keys(preBoot?.ts?.org?.projectLayers ?? {}).sort()) {
        const pPath = projectPathByName.get(pName);
        if (!pPath) continue;
        const pl = await getBoth(`/api/org/rules/layer?kind=project&id=${encodeURIComponent(pPath)}`);
        tsRuleHttpStatuses.push(pl.ts.status);
        rsRuleHttpStatuses.push(pl.rs.status);
        extraTs[`projectLayer:${pName}`] = ex.orgLayer(pl.ts);
        extraRs[`projectLayer:${pName}`] = ex.orgLayer(pl.rs);
      }
    } else if (preBoot?.ts?.org?.enabled === true) {
      // Stored on, read as off by both: the rule routes must say so on both sides (409), not 200 or 500.
      const glob = await getBoth("/api/org/rules/layer?kind=global&id=*");
      tsRuleHttpStatuses.push(glob.ts.status);
      rsRuleHttpStatuses.push(glob.rs.status);
    }
    pushCmp(
      "org-rules",
      compareOrgRules({
        preBootTsOrg: preBoot?.ts?.org ?? null,
        preBootRsOrg: preBoot?.rs?.org ?? null,
        aOrg,
        bOrg,
        tsRules: extraTs,
        rsRules: extraRs,
        tsRuleHttpStatuses,
        rsRuleHttpStatuses,
      }),
    );
  }

  // 10. Managers & manager rules
  {
    const mgrs = await getBoth("/api/assistant/managers");
    const aList = ex.managers(mgrs.ts);
    const bList = ex.managers(mgrs.rs);
    const managedProjects = Array.from(
      new Set([
        ...(aList.valid ? aList.value.filter((m) => m.sessionId).map((m) => m.projectName) : []),
        ...(bList.valid ? bList.value.filter((m) => m.sessionId).map((m) => m.projectName) : []),
      ]),
    ).filter(Boolean);
    const rulesTs = {};
    const rulesRs = {};
    for (const p of managedProjects) {
      const r = await getBoth(`/api/assistant/managers/${encodeURIComponent(p)}/rules`);
      rulesTs[`rules:${p}`] = ex.managerRules(r.ts);
      rulesRs[`rules:${p}`] = ex.managerRules(r.rs);
    }
    pushCmp(
      "managers",
      compareRequired(
        combineChecks({ managers: aList, ...rulesTs }),
        combineChecks({ managers: bList, ...rulesRs }),
        (v) => v.managers.filter((m) => m.sessionId).length,
        () => "manager chats & per-project manager rules match",
      ),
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
    const bootSweep =
      Array.isArray(preBoot?.ts?.openRequestCardIds) && preBoot.ts.openRequestCardIds.length > 0
        ? {
            openRequestCardIds: new Set(preBoot.ts.openRequestCardIds),
            bootFloorMs: Number(preBoot.preBootAt ?? 0),
          }
        : null;
    pushCmp(
      "assistant-cards",
      compareRequired(
        ex.assistantCardsBundle(cards.ts, openCards.ts, waiting.ts, mainSess.ts, aSet.ts, bootSweep),
        ex.assistantCardsBundle(cards.rs, openCards.rs, waiting.rs, mainSess.rs, aSet.rs, bootSweep),
        (v) => `${v.cards.length}c/${v.open.length}o`,
        () => "cards, open cards, waiting, main-session & settings match",
      ),
    );
  }

  // 12. Assistant notes (text hashed, never printed)
  {
    const notes = await getBoth("/api/assistant/notes");
    pushCmp(
      "assistant-notes",
      compareRequired(
        ex.assistantNotes(notes.ts),
        ex.assistantNotes(notes.rs),
        (v) => v.notes.length,
        () => "note count, used chars & text hashes match",
      ),
    );
  }

  // 13. Assistant watches (pre-boot DB rows before active watches were cancelled)
  {
    const checkWatches = (w) =>
      Array.isArray(w) ? { valid: true, value: w } : { valid: false, error: "assistant_watches table missing" };
    pushCmp(
      "assistant-watches",
      compareRequired(
        checkWatches(preBoot.ts.assistantWatches),
        checkWatches(preBoot.rs.assistantWatches),
        (v) => v.length,
        () => "pre-boot watch rows match",
      ),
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
    pushCmp(
      "notifications",
      compareRequired(
        ex.notificationsBundle({
          nSet: nSet.ts,
          nPush: nPush.ts,
          nNtfy: nNtfy.ts,
          nFcm: nFcm.ts,
          nTg: nTg.ts,
          sTg: sTg.ts,
          sClaw: sClaw.ts,
          sClawPaired: sClawPaired.ts,
        }),
        ex.notificationsBundle({
          nSet: nSet.rs,
          nPush: nPush.rs,
          nNtfy: nNtfy.rs,
          nFcm: nFcm.rs,
          nTg: nTg.rs,
          sTg: sTg.rs,
          sClaw: sClaw.rs,
          sClawPaired: sClawPaired.rs,
        }),
        (v) => `paired=${v.clawbotPairedCount}`,
        () => "settings & channel flags match (tokens/keys excluded)",
      ),
    );
  }

  // 15. DB connections (strictly allowlisted metadata; NO passwords/DSNs/SSH keys)
  {
    const dbConns = await getBoth("/api/db/connections");
    pushCmp(
      "db-connections",
      compareRequired(
        ex.dbConnections(dbConns.ts),
        ex.dbConnections(dbConns.rs),
        (v) => v.length,
        () => "names, types, folders & flags match (credentials excluded)",
      ),
    );
  }

  // 16. MCP servers (strictly allowlisted; env/header VALUES excluded, key names kept)
  {
    const mcp = await getBoth("/api/settings/mcp");
    pushCmp(
      "mcp-servers",
      compareRequired(
        ex.mcpServers(mcp.ts),
        ex.mcpServers(mcp.rs),
        (v) => v.length,
        () => "names, transports, commands & env/header key names match (values excluded)",
      ),
    );
  }

  // 17. Vault status & item list (names, tiers, kinds, file counts ONLY — ZERO values!)
  {
    const [vStat, vItems] = await Promise.all([getBoth("/api/vault/status"), getBoth("/api/vault/items")]);
    pushCmp(
      "vault-list",
      compareRequired(
        ex.vault(vStat.ts, vItems.ts),
        ex.vault(vStat.rs, vItems.rs),
        (v) => v.items.length,
        () => "tier status & item names/kinds match (values excluded)",
      ),
    );
  }

  // ---- Print report ----
  if (importReport && typeof importReport === "object") {
    const warnCount = Array.isArray(importReport.warnings) ? importReport.warnings.length : 0;
    const skipCount = Array.isArray(importReport.skipped) ? importReport.skipped.length : 0;
    const tableCount = isPlainObject(importReport.counts) ? Object.keys(importReport.counts).length : 0;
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
}

if (import.meta.main) {
  await runCli();
}
