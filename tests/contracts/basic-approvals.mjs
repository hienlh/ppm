// Paired fixture: remembered approvals (the list, the switch, removing a rule) and the per-project rules Settings shows.
import { existsSync, readFileSync, writeFileSync, statSync } from "node:fs";
import { Database } from "bun:sqlite";
import { compare, call, check, finish, globalEvents, HOMES } from "/contracts/basic-lib.mjs";

const raw = (text) => ({ raw: text, type: "application/json" });
const events = await globalEvents();
const status = ({ status, type }) => ({ status, type });

const open = (side) => new Database(HOMES[side] + "/" + (side === "ts" ? "ppm.db" : "ppm-rs.db"));
const dbs = { ts: open("ts"), rs: open("rs") };
const tables = (side) => dbs[side].query("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'approval_%' ORDER BY name").all().map((r) => r.name);
check("both databases have the rules and tallies tables", JSON.stringify(tables("ts")) === JSON.stringify(tables("rs")), [tables("ts"), tables("rs")]);

const ids = ["11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222", "33333333-3333-4333-8333-333333333333", "AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA"];
const insert = (side, id, project, kind, pattern, label, at, via, used, count) =>
  dbs[side].query("INSERT INTO approval_rules (id, project_key, project_name, kind, pattern, label, created_at, created_via, last_used_at, use_count) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)").run(id, "/key/" + project, project, kind, pattern, label, at, via, used, count);

// ---- the switch
await compare("starts off with no rules", "/api/approval-rules");
await compare("needs login", "/api/approval-rules", "GET", undefined, { login: false });
await compare("turn on", "/api/approval-rules/enabled", "PUT", { enabled: true });
await compare("the switch shows", "/api/approval-rules");
check("a change is announced", await events.seen("approvals:rules_changed"));
events.clear();
await compare("turn on again", "/api/approval-rules/enabled", "PUT", { enabled: true });
check("a change is announced even when nothing changed", await events.seen("approvals:rules_changed"));
await compare("turn off", "/api/approval-rules/enabled", "PUT", { enabled: false });
await compare("a string is no switch", "/api/approval-rules/enabled", "PUT", { enabled: "true" });
await compare("a number is no switch", "/api/approval-rules/enabled", "PUT", { enabled: 1 });
await compare("null is no switch", "/api/approval-rules/enabled", "PUT", { enabled: null });
await compare("missing switch", "/api/approval-rules/enabled", "PUT", {});
await compare("an array body", "/api/approval-rules/enabled", "PUT", []);
await compare("a null body", "/api/approval-rules/enabled", "PUT", raw("null"));
await compare("a number body", "/api/approval-rules/enabled", "PUT", raw("5"));
await compare("invalid json", "/api/approval-rules/enabled", "PUT", raw("{"));
await compare("no body", "/api/approval-rules/enabled", "PUT");
await compare("the switch is still off", "/api/approval-rules");
await compare("the switch needs login", "/api/approval-rules/enabled", "PUT", { enabled: true }, { login: false });
await compare("turn on to read it later", "/api/approval-rules/enabled", "PUT", { enabled: true });

// ---- rules
for (const side of ["ts", "rs"]) {
  insert(side, ids[0], "alpha", "bash", "git status", "Run `git status`", 1000, "chat", null, 0);
  insert(side, ids[1], "alpha", "tool", "WebFetch", "Fetch a page", 2000, "telegram", 3000, 4);
  insert(side, ids[2], "beta", "edits", "src", "Edit files in src", 2000, "assistant_card", null, 0);
  insert(side, ids[3], "beta", "bash", "bun test", "Run `bun test`", 500, "chat", 600, 1);
}
await compare("rules, newest first", "/api/approval-rules");
await compare("deleting a rule needs login", "/api/approval-rules/" + ids[0], "DELETE", undefined, { login: false });
events.clear();
await compare("delete a rule", "/api/approval-rules/" + ids[0], "DELETE");
check("a removal is announced", await events.seen("approvals:rules_changed"));
await compare("the rule is gone", "/api/approval-rules");
events.clear();
await compare("delete it again", "/api/approval-rules/" + ids[0], "DELETE");
await Bun.sleep(300);
check("a refused removal is not announced", !events.out.ts.some((e) => e.type === "approvals:rules_changed") && !events.out.rs.some((e) => e.type === "approvals:rules_changed"));
await compare("an id in capitals", "/api/approval-rules/" + ids[3], "DELETE");
await compare("an id that is not an id", "/api/approval-rules/abc", "DELETE");
await compare("36 characters that are not hex", "/api/approval-rules/" + "z".repeat(36), "DELETE");
await compare("36 hex characters nobody has", "/api/approval-rules/" + "0".repeat(36), "DELETE");
await compare("an id with a space", "/api/approval-rules/" + ids[1].slice(0, 35) + "%20", "DELETE");
await compare("a rule of the other table is not an id", "/api/approval-rules/" + "-".repeat(36), "DELETE");
await compare("rules left", "/api/approval-rules");

// ---- the older per-project rules in Settings
const file = (side) => HOMES[side] + "/approval-rules.json";
await compare("no saved project rules", "/api/settings/approval-rules");
await compare("project rules need login", "/api/settings/approval-rules", "GET", undefined, { login: false });
const saved = {
  version: 1,
  projects: {
    "/a/proj": [{ key: "bash:git status", label: "`git status` commands", savedAt: "2026-11-01T00:00:00.000Z" }, { key: "edits", label: "file edits", savedAt: "2026-11-02T00:00:00.000Z" }],
    "/b/proj": [{ key: "tool:WebFetch", label: "WebFetch", savedAt: "2026-11-03T00:00:00.000Z" }],
  },
};
for (const side of ["ts", "rs"]) writeFileSync(file(side), JSON.stringify(saved, null, 2), { mode: 0o600 });
await compare("saved project rules", "/api/settings/approval-rules");
await compare("remove with no body", "/api/settings/approval-rules", "DELETE");
await compare("remove with a null body", "/api/settings/approval-rules", "DELETE", raw("null"));
await compare("remove with invalid json", "/api/settings/approval-rules", "DELETE", raw("{"));
await compare("remove without a key", "/api/settings/approval-rules", "DELETE", { projectPath: "/a/proj" });
await compare("remove without a project", "/api/settings/approval-rules", "DELETE", { key: "edits" });
await compare("remove with numbers", "/api/settings/approval-rules", "DELETE", { projectPath: 1, key: 2 });
await compare("remove from an unknown project", "/api/settings/approval-rules", "DELETE", { projectPath: "/nope", key: "edits" });
await compare("remove an unknown key", "/api/settings/approval-rules", "DELETE", { projectPath: "/a/proj", key: "nope" });
await compare("remove needs login", "/api/settings/approval-rules", "DELETE", { projectPath: "/a/proj", key: "edits" }, { login: false });
await compare("remove one rule", "/api/settings/approval-rules", "DELETE", { projectPath: "/a/proj", key: "edits" });
await compare("one rule fewer", "/api/settings/approval-rules");
await compare("remove the last rule of a project", "/api/settings/approval-rules", "DELETE", { projectPath: "/b/proj", key: "tool:WebFetch" });
await compare("the project is gone", "/api/settings/approval-rules");
{
  const files = ["ts", "rs"].map((side) => JSON.parse(readFileSync(file(side), "utf8")));
  const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
  check("the files agree", JSON.stringify(canon(files[0])) === JSON.stringify(canon(files[1])) && Object.keys(files[0].projects).join() === "/a/proj", files);
  const modes = ["ts", "rs"].map((side) => statSync(file(side)).mode & 0o777);
  check("the file stays private", modes[0] === modes[1], modes);
  check("no temporary file is left", !existsSync(file("ts") + ".tmp") && !existsSync(file("rs") + ".tmp"));
}
for (const side of ["ts", "rs"]) writeFileSync(file(side), "not json");
await compare("an unreadable file lists nothing", "/api/settings/approval-rules");
await compare("an unreadable file has nothing to remove", "/api/settings/approval-rules", "DELETE", { projectPath: "/a/proj", key: "edits" });
for (const side of ["ts", "rs"]) writeFileSync(file(side), JSON.stringify({ version: 2, projects: { "/a": [{ key: "k" }] } }));
await compare("another version lists nothing", "/api/settings/approval-rules");

events.close();
finish("basic-approvals");
