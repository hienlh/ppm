// Paired fixture: the API proxy, the access password, Settings → Design and the AI provider read and probe routes.
import { mkdirSync, writeFileSync } from "node:fs";
import { compare, call, check, finish, globalEvents, tokens } from "/contracts/basic-lib.mjs";

const raw = (text) => ({ raw: text, type: "application/json" });
const events = await globalEvents();
const settled = () => Bun.sleep(300);
const sections = (side) => events.out[side].filter((e) => e.type === "settings:changed").map((e) => e.section);
const sameSections = async (label, expected) => {
  await settled();
  const [a, b] = [sections("ts"), sections("rs")];
  check(label + " " + JSON.stringify(a), JSON.stringify(a) === JSON.stringify(b) && JSON.stringify(a) === JSON.stringify(expected), { ts: a, rs: b, expected });
  events.clear();
};
const malformed = ["{", "[", '{"a":', "nope", "{'a':1}", "1 2", ""];
// Both servers run in one scratch with a single HOME and each reads it for itself.
const home = process.env.HOME;
const generated = (view) => JSON.parse(JSON.stringify(view).replace(/ppm-proxy-[0-9a-f]{32}/g, "ppm-proxy-GEN").replace(/ppm-…/g, "ppm-…"));
const proxy = (label, body, query = "") => compare(label, "/api/settings/proxy" + query, "PUT", body, { normalize: generated });
const proxyGet = (label, query = "") => compare(label, "/api/settings/proxy" + query, "GET", undefined, { normalize: generated });

// ---- API proxy
await proxyGet("starts empty");
await sameSections("reads announce nothing", []);
await proxy("switch on", { enabled: true });
await sameSections("a proxy change is announced", ["proxy"]);
await proxyGet("the switch shows");
await proxy("a key", { authKey: "abcdefghij" });
await proxyGet("masked", "");
await proxyGet("revealed", "?reveal=1");
await proxyGet("revealed with true", "?reveal=true");
for (const q of ["?reveal=0", "?reveal=yes", "?reveal=", "?reveal", "?reveal=1&reveal=0", "?reveal=0&reveal=1", "?reveal=TRUE", "?other=1"]) await proxyGet("query " + q, q);
await proxy("revealed in the answer", { authKey: "abcdefghij" }, "?reveal=1");
for (const key of ["ab", "abc", "abcd", "abcde", "é", "😀😀😀😀😀😀", "x", " spaced key ", "a".repeat(500)]) {
  await proxy("key " + JSON.stringify(key).slice(0, 30), { authKey: key });
  await proxyGet("masked after " + JSON.stringify(key).slice(0, 30));
}
await proxy("a number key is kept as text", { authKey: 5 }, "?reveal=1");
await proxy("a float key", { authKey: 1.5 }, "?reveal=1");
await proxy("a big number key", { authKey: 1e21 }, "?reveal=1");
await proxy("zero key", { authKey: 0 }, "?reveal=1");
await proxy("true key", { authKey: true }, "?reveal=1");
await proxy("false key", { authKey: false }, "?reveal=1");
await proxy("empty key removes it", { authKey: "" }, "?reveal=1");
await proxy("null key", { authKey: null }, "?reveal=1");
await proxy("object key", { authKey: {} });
await proxy("array key", { authKey: [1] });
await proxy("generate", { generateKey: true }, "?reveal=1");
await proxy("generate by a truthy string", { generateKey: "no" }, "?reveal=1");
await proxy("generate by an object", { generateKey: {} }, "?reveal=1");
await proxy("generateKey 0 changes nothing", { generateKey: 0 });
await proxy("generateKey wins over authKey", { generateKey: true, authKey: "mine" }, "?reveal=1");
await proxy("generateKey false lets authKey in", { generateKey: false, authKey: "mine2" }, "?reveal=1");
await proxy("a custom key", { authKey: "custom" }, "?reveal=1");
await proxy("switch off", { enabled: false });
await proxy("switch an unknown value", { enabled: "yes" });
await proxy("switch null", { enabled: null });
await proxy("switch a number", { enabled: 1 });
await proxy("on, then a bad key: the switch is kept", { enabled: true, authKey: {} });
await proxyGet("the switch was kept");
await proxy("a bad switch stops before the key", { enabled: "x", authKey: "never" });
await proxyGet("the key was not taken");
await proxy("empty body object", {});
await proxy("an array body", []);
await proxy("a string body", raw('"x"'));
await proxy("a number body", raw("5"));
await proxy("a null body", raw("null"));
for (const text of malformed) await proxy("malformed " + JSON.stringify(text), raw(text));
await proxy("needs login", { enabled: true }, "");
await compare("reading needs login", "/api/settings/proxy", "GET", undefined, { login: false });
await compare("writing needs login", "/api/settings/proxy", "PUT", { enabled: true }, { login: false });
events.clear();

// ---- design
const project = (side) => "/scratch/pp/" + side + "/designproj";
for (const side of ["ts", "rs"]) {
  const dir = project(side);
  mkdirSync(dir + "/.claude/skills/my-skill", { recursive: true });
  writeFileSync(dir + "/.claude/skills/my-skill/SKILL.md", "---\nname: my-skill\ndescription: Does things for the project\n---\nBody\n");
  mkdirSync(dir + "/.claude/commands", { recursive: true });
  writeFileSync(dir + "/.claude/commands/deploy.md", "---\ndescription: Deploy it\nargument-hint: <env>\n---\nDeploy $ARGUMENTS\n");
  mkdirSync(dir + "/.claude/agents", { recursive: true });
  writeFileSync(dir + "/.claude/agents/helper.md", "---\nname: helper\ndescription: An agent\n---\nHelp\n");
  mkdirSync(dir + "/.agents/skills/other", { recursive: true });
  writeFileSync(dir + "/.agents/skills/other/SKILL.md", "---\nname: other\ndescription: Not for Claude\n---\nOther\n");
  mkdirSync(dir + "/.ppm/skills/ppm-only", { recursive: true });
  writeFileSync(dir + "/.ppm/skills/ppm-only/SKILL.md", "---\nname: ppm-only\ndescription: PPM's own folder\n---\nX\n");
  await call(side, "/api/projects", "POST", { path: dir, name: "designproj" });
}
mkdirSync(home + "/.claude/skills/user-skill", { recursive: true });
writeFileSync(home + "/.claude/skills/user-skill/SKILL.md", "---\nname: user-skill\ndescription: A user-level skill\n---\nU\n");
await compare("starts empty", "/api/settings/design");
await compare("fresh", "/api/settings/design?fresh=1");
await compare("for a project", "/api/settings/design?project=designproj");
await compare("for an unknown project", "/api/settings/design?project=nope");
await compare("an empty project name", "/api/settings/design?project=");
await compare("project twice: the first wins", "/api/settings/design?project=designproj&project=nope");
await compare("needs login", "/api/settings/design", "GET", undefined, { login: false });
events.clear();
await compare("save", "/api/settings/design", "PUT", { instructions: "Use bold colours." });
await sameSections("a design change is announced", ["design"]);
await compare("it shows", "/api/settings/design");
await compare("empty saves empty", "/api/settings/design", "PUT", { instructions: "" });
await compare("trimmed", "/api/settings/design", "PUT", { instructions: "  \n hi there \n\n" });
await compare("windows line ends", "/api/settings/design", "PUT", { instructions: "a\r\nb\rc\nd" });
await compare("kept inner blank lines", "/api/settings/design", "PUT", { instructions: "a\n\n\nb" });
await compare("8192 bytes exactly", "/api/settings/design", "PUT", { instructions: "x".repeat(8192) });
await compare("8193 bytes", "/api/settings/design", "PUT", { instructions: "x".repeat(8193) });
await compare("4096 two-byte characters", "/api/settings/design", "PUT", { instructions: "é".repeat(4096) });
await compare("4097 two-byte characters", "/api/settings/design", "PUT", { instructions: "é".repeat(4097) });
await compare("emoji: 2049 four-byte", "/api/settings/design", "PUT", { instructions: "😀".repeat(2049) });
await compare("size is counted after trimming", "/api/settings/design", "PUT", { instructions: "  " + "x".repeat(8192) + "  " });
await compare("a NUL", "/api/settings/design", "PUT", { instructions: "a\u0000b" });
await compare("a NUL past the limit", "/api/settings/design", "PUT", { instructions: "\u0000" + "x".repeat(9000) });
await compare("a number", "/api/settings/design", "PUT", { instructions: 5 });
await compare("null", "/api/settings/design", "PUT", { instructions: null });
await compare("missing", "/api/settings/design", "PUT", {});
await compare("an array body", "/api/settings/design", "PUT", []);
await compare("a string body", "/api/settings/design", "PUT", raw('"x"'));
await compare("a null body", "/api/settings/design", "PUT", raw("null"));
for (const text of malformed) await compare("malformed " + JSON.stringify(text), "/api/settings/design", "PUT", raw(text));
await compare("extra fields are ignored", "/api/settings/design", "PUT", { instructions: "kept", other: 1 });
await compare("needs login to write", "/api/settings/design", "PUT", { instructions: "x" }, { login: false });
await compare("the last good text stands", "/api/settings/design?project=designproj");
await sameSections("only the accepted saves were announced", ["design", "design", "design", "design", "design", "design", "design", "design"]);
// The skill install downloads a pinned package; here both fail to download, and say so differently.
const [a, b] = await Promise.all(["ts", "rs"].map((side) => call(side, "/api/settings/design/skill", "POST")));
check("the skill install fails the same way (status and shape)", a.status === b.status && a.body.ok === b.body.ok && typeof a.body.error === "string" && typeof b.body.error === "string", { ts: a.body, rs: b.body });
await compare("the skill install needs login", "/api/settings/design/skill", "POST", undefined, { login: false });

// ---- AI providers
const probe = (view) => JSON.parse(JSON.stringify(view, (key, value) => (["lastProbeAt", "nextProbeAt"].includes(key) ? (value ? "TIME" : value) : key === "reason" ? "REASON" : value)));
await compare("status", "/api/settings/ai/providers/status", "GET", undefined, { normalize: probe });
await compare("probe codex", "/api/settings/ai/providers/codex/probe", "POST", undefined, { normalize: probe });
await compare("status after a probe", "/api/settings/ai/providers/status", "GET", undefined, { normalize: probe });
const [first] = await Promise.all([call("ts", "/api/settings/ai/providers/codex/probe", "POST")]);
const [second] = await Promise.all([call("rs", "/api/settings/ai/providers/codex/probe", "POST")]);
const gap = (r) => Math.round((Date.parse(r.body.data.nextProbeAt) - Date.parse(r.body.data.lastProbeAt)) / 1000);
check("a probe's next time follows the backoff (+" + gap(first) + " s)", gap(first) === gap(second), { ts: first.body, rs: second.body });
for (const id of ["claude", "nope", "antigravity", "agy", "mock", "cursor", "CODEX", "claude%20"]) {
  await compare("probe " + JSON.stringify(id), "/api/settings/ai/providers/" + id + "/probe", "POST");
}
// ppm-rs lists the Claude models by family (ppm/242), TS in its table's order: the same rows either way.
const byModel = (r) => (Array.isArray(r.body?.data) ? { ...r, body: { ...r.body, data: [...r.body.data].sort((x, y) => String(x.value).localeCompare(String(y.value))) } } : r);
for (const id of ["claude", "codex", "nope", "antigravity", "agy", "mock", "cursor", "Claude", "claude%20"]) {
  await compare("models " + id, "/api/settings/ai/providers/" + id + "/models", "GET", undefined, id === "claude" ? { normalize: byModel } : undefined);
  await compare("effort status " + id, "/api/settings/ai/providers/" + id + "/effort-status", "GET");
}
await compare("effort for a model", "/api/settings/ai/providers/claude/effort-status?model=claude-opus-4-6", "GET");
await compare("effort for an empty model", "/api/settings/ai/providers/claude/effort-status?model=", "GET");
mkdirSync(home + "/.claude", { recursive: true });
writeFileSync(home + "/.claude/settings.json", JSON.stringify({ env: { CLAUDE_CODE_EFFORT_LEVEL: "max" }, maxEffortLevel: "high", modelSettings: { "claude-opus-4-6": { maxEffortLevel: "low" } } }));
await compare("effort with a user setting", "/api/settings/ai/providers/claude/effort-status", "GET");
await compare("effort with a user setting for a model", "/api/settings/ai/providers/claude/effort-status?model=claude-opus-4-6", "GET");
await compare("effort for a model with a date suffix", "/api/settings/ai/providers/claude/effort-status?model=claude-opus-4-6-20260101", "GET");
await compare("effort for another model", "/api/settings/ai/providers/claude/effort-status?model=claude-sonnet-5", "GET");
await compare("the Antigravity account", "/api/settings/ai/providers/antigravity/account", "GET");
for (const path of ["status", "codex/probe", "claude/models", "claude/effort-status", "antigravity/account"]) {
  await compare("needs login " + path, "/api/settings/ai/providers/" + path, path.endsWith("probe") ? "POST" : "GET", undefined, { login: false });
}
await sameSections("providers announce nothing", []);

// ---- the access password
const pw = (label, body, opts = {}) => compare(label, "/api/settings/auth/password", "PUT", body, opts);
const cur = (side) => tokens[side];
const both = (build, label, opts) => (async () => {
  const [a, b] = [await call("ts", "/api/settings/auth/password", "PUT", build("ts"), opts), await call("rs", "/api/settings/auth/password", "PUT", build("rs"), opts)];
  const canon = (v) => JSON.stringify(v, (k, x) => (x && typeof x === "object" && !Array.isArray(x) ? Object.fromEntries(Object.entries(x).sort(([p], [q]) => (p < q ? -1 : 1))) : x));
  check(label + " -> " + a.status, a.status === b.status && canon(a.body) === canon(b.body), { ts: a.body, rs: b.body });
  return [a, b];
})();
await both((s) => ({ current: cur(s), password: "", confirm: "" }), "an empty password");
await both((s) => ({ current: cur(s), password: "   ", confirm: "   " }), "a blank password");
await both((s) => ({ current: cur(s), password: 1234, confirm: 1234 }), "a numeric password");
await both((s) => ({ current: cur(s) }), "no password");
await both((s) => ({ current: cur(s), password: "abcd" }), "no confirmation");
await both((s) => ({ current: cur(s), password: "abcd", confirm: "abce" }), "a different confirmation");
await both((s) => ({ current: cur(s), password: " abcd", confirm: "abcd" }), "a confirmation that differs by padding");
await both((s) => ({ current: cur(s), password: "abc", confirm: "abc" }), "three characters");
await both((s) => ({ current: cur(s), password: " abc ", confirm: " abc " }), "three characters padded");
await both((s) => ({ current: cur(s), password: "😀", confirm: "😀" }), "one emoji is two units");
await pw("a null body", raw("null"));
await pw("an array body", []);
await pw("malformed", raw("{"));
await pw("malformed: empty", raw(""));
await pw("a number body", raw("5"));
await pw("needs login", { current: "x", password: "abcd", confirm: "abcd" }, { login: false });
await pw("wrong current", { current: "wrong", password: "abcd", confirm: "abcd" });
await pw("current a number", { current: 5, password: "abcd", confirm: "abcd" });
// a right password still resets the count of wrong ones
const rights = await both((s) => ({ current: cur(s), password: "  newpass1  ", confirm: "  newpass1  " }), "a good change, trimmed");
check("the answer carries the new token", rights[0].body.data?.token === "newpass1" && rights[1].body.data?.token === "newpass1", rights.map((r) => r.body));
const old = { ts: tokens.ts, rs: tokens.rs };
tokens.ts = "newpass1"; tokens.rs = "newpass1";
for (const side of ["ts", "rs"]) check("the old token is refused on " + side, (await call(side, "/api/settings/theme", "GET", undefined, { login: false, headers: { Authorization: "Bearer " + old[side] } })).status === 401, side);
for (const side of ["ts", "rs"]) check("the new token works on " + side, (await call(side, "/api/settings/theme")).status === 200, side);
await both(() => ({ current: "newpass1", password: "newpass2", confirm: "newpass2" }), "change again with the new password");
tokens.ts = "newpass2"; tokens.rs = "newpass2";
await both(() => ({ current: "newpass1", password: "newpass3", confirm: "newpass3" }), "the previous password no longer counts");
await both(() => ({ current: "newpass2", password: "newpass2", confirm: "newpass2" }), "the same password again");
// four wrong in a row, a right one, then five wrong in a row locks
for (let i = 0; i < 4; i++) await both(() => ({ current: "wrong" + i, password: "abcd", confirm: "abcd" }), "wrong guess " + (i + 1));
await both(() => ({ current: "newpass2", password: "newpass2", confirm: "newpass2" }), "the right one clears the count");
for (let i = 0; i < 4; i++) await both(() => ({ current: "wrong" + i, password: "abcd", confirm: "abcd" }), "after the reset, wrong guess " + (i + 1));
await both(() => ({ current: "wrong4", password: "abcd", confirm: "abcd" }), "the fifth wrong guess locks");
await both(() => ({ current: "newpass2", password: "newpass2", confirm: "newpass2" }), "locked: the right password is refused too");
await both(() => ({}), "locked: no password");
await sameSections("a password change is announced to nobody", []);
events.close();
finish("basic-settings-access");
