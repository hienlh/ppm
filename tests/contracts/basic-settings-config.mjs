// Paired fixture: the trace's two limits and `ppm config set`'s single-key write.
import assert from "node:assert/strict";
import { compare, call, check, finish, globalEvents, maskPaths, HOMES } from "/contracts/basic-lib.mjs";

maskPaths(HOMES.ts + "/", HOMES.rs + "/");
const raw = (text) => ({ raw: text, type: "application/json" });
const events = await globalEvents();
const sections = (side) => events.out[side].filter((e) => e.type === "settings:changed").map((e) => e.section);
const sameSections = async (label, expected) => {
  await Bun.sleep(300);
  const [a, b] = [sections("ts"), sections("rs")];
  check(label + " " + JSON.stringify(a), JSON.stringify(a) === JSON.stringify(b) && JSON.stringify(a) === JSON.stringify(expected), { ts: a, rs: b, expected });
  events.clear();
};
// The reference opens its trace database at start; this server keeps none, so its size and oldest row are not compared.
const noFile = (view) => JSON.parse(JSON.stringify(view, (k, v) => (k === "sizeBytes" || k === "oldestTs" ? "-" : v)));

// ---- session trace
const ST = "/api/settings/session-trace";
const st = (label, body, opts) => compare(label, ST, "PUT", body, { normalize: noFile, ...opts });
const stBodies = {
  "a null body": raw("null"), "a list": raw("[]"), "a number": raw("5"), "a string": raw('"s"'), malformed: raw("{"), empty: undefined, "an empty object": {},
  "retention only": { retention_days: 5 }, "retention as text": { retention_days: "5" }, "retention null": { retention_days: null }, "retention 0": { retention_days: 0 },
  "retention 1.5": { retention_days: 1.5 }, "retention negative": { retention_days: -1 }, "retention true": { retention_days: true }, "retention a list": { retention_days: [5] },
  "retention whole with a fraction": raw('{"retention_days":10.0}'), "size 49": { max_size_mb: 49 }, "size 50": { max_size_mb: 50 }, "size as text": { max_size_mb: "60" },
  "size null": { max_size_mb: null }, both: { retention_days: 7, max_size_mb: 100 }, "extra fields": { retention_days: 8, other: 1 }, "huge retention": { retention_days: 1e15 },
  "a bad retention beside a bad size": { retention_days: 0, max_size_mb: 1 }, "a good retention beside a bad size": { retention_days: 9, max_size_mb: 1 },
};
for (const [label, body] of Object.entries(stBodies)) await st(label, body);
await sameSections("accepted trace limits are announced", Array(7).fill("session-trace"));
await st("needs login", {}, { login: false });
await sameSections("a refused call announces nothing", []);

// ---- config-key
const CK = "/api/settings/config-key";
const both = async (label, body, headers = {}) => {
  const [a, b] = [await call("ts", CK, "PUT", body, { headers }), await call("rs", CK, "PUT", body, { headers })];
  const view = (r) => ({ status: r.status, type: r.type, body: r.body });
  try { assert.deepEqual(view(b), view(a)); check("PUT config-key " + label + " -> " + a.status, true); } catch { check("PUT config-key " + label, false, { ts: view(a), rs: view(b) }); }
};
const set = (label, key, value, headers) => both(label, { key, value }, headers);
const shapes = {
  "no body": undefined, "a null body": raw("null"), "a list body": raw("[]"), "a string body": raw('"s"'), malformed: raw("{"), "no key": { value: 1 }, "an empty key": { key: "", value: 1 },
  "a numeric key": { key: 5, value: 1 }, "no value": { key: "log_level" },
};
for (const [label, body] of Object.entries(shapes)) await both(label, body);
events.clear();

const cases = [
  ["log_level null", "log_level", null], ["log level in capitals", "log_level", "WARN"], ["an unknown level", "log_level", "loud"], ["a numeric level", "log_level", 5],
  ["a padded level", "log_level", " debug "],
  ["device name", "device_name", "Mac"], ["a numeric device name", "device_name", 5], ["an object device name", "device_name", { a: 1 }], ["a list device name", "device_name", [1, 2]],
  ["a list with a null", "device_name", [1, null, [2, 3]]], ["a null device name", "device_name", null], ["a long device name", "device_name", "x".repeat(300)], ["a true device name", "device_name", true],
  ["a fractional device name", "device_name", 1.5], ["a large device name", "device_name", 1e21],
  ["audit days", "query_audit.retention_days", 10], ["audit days as text", "query_audit.retention_days", "12"], ["audit days 0", "query_audit.retention_days", 0],
  ["audit days 1.5", "query_audit.retention_days", 1.5], ["audit days text", "query_audit.retention_days", "x"], ["audit days null", "query_audit.retention_days", null],
  ["audit days hex", "query_audit.retention_days", "0x10"], ["audit days exponent", "query_audit.retention_days", "1e2"], ["audit days true", "query_audit.retention_days", true],
  ["audit days padded", "query_audit.retention_days", " 7 "], ["audit days blank", "query_audit.retention_days", ""], ["audit days octal", "query_audit.retention_days", "0o17"],
  ["audit days binary", "query_audit.retention_days", "0b11"], ["audit days with a sign", "query_audit.retention_days", "+9"], ["audit days with a dot", "query_audit.retention_days", "5."],
  ["audit days infinity", "query_audit.retention_days", "Infinity"], ["audit days a list", "query_audit.retention_days", [3]], ["audit days a long digit run", "query_audit.retention_days", "1_0"],
  ["audit size", "query_audit.max_size_mb", 30], ["trace days", "session_trace.retention_days", 9], ["trace size", "session_trace.max_size_mb", 10],
  ["trace size negative", "session_trace.max_size_mb", -5],
  ["default provider", "ai.default_provider", "claude"], ["an unknown provider", "ai.default_provider", "nope"], ["codex when not configured", "ai.default_provider", "codex"],
  ["a numeric provider", "ai.default_provider", 5],
  ["provider mode", "ai.new_chat_provider_mode", "default"], ["a bad provider mode", "ai.new_chat_provider_mode", "x"], ["a numeric provider mode", "ai.new_chat_provider_mode", 5],
  ["share context off", "ai.share_provider_context", false], ["share context '1'", "ai.share_provider_context", "1"], ["share context 'true'", "ai.share_provider_context", "true"],
  ["share context 'yes'", "ai.share_provider_context", "yes"], ["share context 1", "ai.share_provider_context", 1], ["share context null", "ai.share_provider_context", null],
  ["share context '0'", "ai.share_provider_context", "0"],
  ["leftover 30", "ai.leftover_processes_idle_minutes", 30], ["leftover 1441", "ai.leftover_processes_idle_minutes", 1441], ["leftover 1.5", "ai.leftover_processes_idle_minutes", 1.5],
  ["leftover -1", "ai.leftover_processes_idle_minutes", -1], ["leftover '0'", "ai.leftover_processes_idle_minutes", "0"], ["leftover 1440", "ai.leftover_processes_idle_minutes", 1440],
  ["warn 20", "ai.memory_warn_free_gb", 20], ["warn 7.5", "ai.memory_warn_free_gb", 7.5], ["warn 7.3", "ai.memory_warn_free_gb", 7.3], ["warn 513", "ai.memory_warn_free_gb", 513],
  ["warn -1", "ai.memory_warn_free_gb", -1], ["warn 512", "ai.memory_warn_free_gb", 512], ["block 0", "ai.memory_block_free_gb", 0], ["block 2.5 as text", "ai.memory_block_free_gb", "2.5"],
  ["release 120", "ai.idle_cli_release_minutes", 120], ["release 10081", "ai.idle_cli_release_minutes", 10081], ["release 2.5", "ai.idle_cli_release_minutes", 2.5],
  ["release 10080", "ai.idle_cli_release_minutes", 10080],
  ["a secret", "auth.token", "x"], ["a tunnel token", "tunnel.namedTunnelToken", "x"], ["a provider key", "ai.providers.claude.api_key", "x"], ["fcm", "fcm", "x"],
  ["assistant servers", "assistant.mcp_servers", "x"], ["below a secret", "auth.token.x", "x"], ["an embedding key", "ai.memory.embedding.api_key", 1],
  ["theme", "theme", "x"], ["theme mode", "theme.mode", "dark"], ["providers", "ai.providers", 1], ["a provider model", "ai.providers.claude.model", "x"], ["ntfy", "ntfy.server", "x"],
  ["telegram", "telegram", 1], ["notifications", "notifications.x", 1], ["clawbot", "clawbot.enabled", true], ["projects", "projects", 1], ["remembered approvals", "remembered_approvals", 1],
  ["agent org", "agent_org.enabled", true],
  ["port", "port", 8090], ["port as text", "port", "8091"], ["port 0", "port", 0], ["port 65536", "port", 65536], ["port 65535", "port", 65535], ["port 80.5", "port", 80.5],
  ["host", "host", "127.0.0.1"], ["numeric host", "host", 5],
  ["tunnel switch", "tunnel.enabled", false], ["tunnel mode", "tunnel.mode", "named"], ["the whole tunnel", "tunnel", 1], ["the whole auth", "auth", 1],
  ["share host", "share_host.enabled", true], ["share host mode", "share_host.mode", "x"], ["cloud url", "cloud_url", "x"],
  ["assistant news", "assistant.restart_news", false], ["assistant manager mode", "assistant.manager_default_mode", "x"], ["assistant provider", "assistant.default_provider", "claude"],
  ["assistant instructions", "assistant.instructions", "hi"], ["assistant read-only commands", "assistant.auto_readonly_commands", "0"], ["assistant on own", "assistant.act_on_own", "true"],
  ["assistant folders", "assistant.report_file_dirs", "x"], ["assistant unknown", "assistant.nope", 1],
  ["android", "android.x", 1], ["ppm tools", "ai.ppm_tools", 1], ["a ppm tool", "ai.ppm_tools.x", true], ["tab tools", "ai.tab_tools", 1], ["a tab tool", "ai.tab_tools.x", 1],
  ["browser tabs", "web_browser.maxTabs", 6], ["browser audio", "web_browser.audio", false], ["browser path", "web_browser.browserPath", "x"], ["the whole browser", "web_browser", 1],
  ["browser tabs 99", "web_browser.maxTabs", 99], ["browser unknown", "web_browser.nope", 1], ["browser fps as text", "web_browser.fpsCap", "20"], ["browser lan off", "web_browser.allowLan", "false"],
  ["an unknown key", "nope", 1], ["a group", "ai", 1], ["an unknown ai key", "ai.nope", 1], ["__proto__", "__proto__", 1], ["below a string", "log_level.x", 1],
  ["below a name", "device_name.x", 1], ["below a provider", "ai.default_provider.x", 1], ["feature intros", "feature_intros", 1], ["collab depth", "ai.session_collab.maxDepth", 5],
  ["a key with a trailing dot", "ai.", 1], ["a key with a leading dot", ".port", 1], ["a key in capitals", "LOG_LEVEL", "info"],
];
for (const [label, key, value] of cases) await set(label, key, value);
await Bun.sleep(300);
{
  const [a, b] = [sections("ts"), sections("rs")];
  check("the same sections are announced for the writes (" + a.length + ")", a.length > 20 && JSON.stringify(a) === JSON.stringify(b), { ts: a, rs: b });
  events.clear();
}

// ---- from an AI chat: exposure keys are refused, plain ones pass
const chat = { "X-PPM-AI-Chat": "1" };
for (const [label, key, value] of [["port", "port", 8090], ["host", "host", "1.2.3.4"], ["tunnel", "tunnel.enabled", true], ["tunnel mode", "tunnel.mode", "named"],
  ["a plain one", "ai.leftover_processes_idle_minutes", 3], ["the log level", "log_level", "info"], ["the browser", "web_browser.maxTabs", 5], ["a secret", "auth.token", "x"],
  ["a dedicated one", "theme", "x"], ["an unknown one", "nope", 1], ["the assistant", "assistant.act_on_own", true], ["the proxy-less header 0", "log_level", "warn"]]) {
  await set("from a chat: " + label, key, value, chat);
}
await set("a header that is not 1", "port", 8100, { "X-PPM-AI-Chat": "0" });
await set("a header in lower case", "port", 8101, { "x-ppm-ai-chat": "1" });
await sameSections("a chat's accepted writes are announced too", ["ai"]);

// ---- the writes are visible where they are read
await compare("the AI settings after the writes", "/api/settings/ai");
await compare("trace limits after config-key writes", ST, "PUT", {}, { normalize: noFile });
await compare("the proxy's port after the port writes", "/api/settings/proxy");
await compare("config-key needs login", CK, "PUT", { key: "log_level", value: "info" }, { login: false });
events.close();
finish("basic-settings-config");
