// Paired fixture: Settings → MCP (list with the first-read import, add, read, update, remove, import from ~/.claude.json).
import { writeFileSync, rmSync } from "node:fs";
import { compare, check, finish, globalEvents } from "/contracts/basic-lib.mjs";

const raw = (text) => ({ raw: text, type: "application/json" });
const events = await globalEvents();
const sections = (side) => events.out[side].filter((e) => e.type === "settings:changed").map((e) => e.section);
const sameSections = async (label, expected) => {
  await Bun.sleep(300);
  const [a, b] = [sections("ts"), sections("rs")];
  check(label + " " + JSON.stringify(a), JSON.stringify(a) === JSON.stringify(b) && JSON.stringify(a) === JSON.stringify(expected), { ts: a, rs: b, expected });
  events.clear();
};
const times = (view) => JSON.parse(JSON.stringify(view, (k, v) => (k === "createdAt" || k === "updatedAt" ? "TIME" : v)));
const P = "/api/settings/mcp";
const claudeJson = process.env.HOME + "/.claude.json";
rmSync(claudeJson, { force: true });
const good = { command: "x" };
const post = (label, body, opts = {}) => compare(label, P, "POST", body, opts);

// ---- reading an empty list, with and without a file to import from
await compare("empty list", P, "GET", undefined, { normalize: times });
await compare("preview with no file", P + "/import/preview");
await compare("import with no file", P + "/import", "POST");
await sameSections("nothing announced yet", []);

// ---- add
const bodies = {
  "a null body": raw("null"), "an array body": [], "a number body": raw("5"), "a string body": raw('"s"'), "malformed": raw("{"), "empty": undefined,
  "an empty object": {}, "no config": { name: "a" }, "a null config": { name: "a", config: null }, "a numeric name": { name: 5, config: good },
  "a true name": { name: true, config: good }, "a false name": { name: false, config: good }, "a zero name": { name: 0, config: good },
  "a one-element list name": { name: ["a"], config: good }, "a longer list name": { name: ["a", "b"], config: good }, "an empty list name": { name: [], config: good },
  "an object name": { name: {}, config: good }, "a null name": { name: null, config: good }, "an empty name": { name: "", config: good },
  "a name with a space": { name: "a b", config: good }, "a leading dash": { name: "-a", config: good }, "a leading underscore": { name: "_a", config: good },
  "51 characters": { name: "a".repeat(51), config: good }, "50 characters": { name: "b".repeat(50), config: good },
  "an accented name": { name: "é", config: good }, "digits only": { name: "123", config: good }, "a trailing newline": { name: "ab\n", config: good },
  "a string config": { name: "c1", config: "x" }, "an array config": { name: "c2", config: [] }, "a number config": { name: "c3", config: 5 }, "a true config": { name: "c3b", config: true },
  "type a number": { name: "t5", config: { type: 5, command: "x" } }, "type empty": { name: "te", config: { type: "", command: "x" } }, "type null": { name: "tn", config: { type: null, command: "x" } },
  "type unknown": { name: "tb", config: { type: "ws", command: "x" } }, "an http server": { name: "h1", config: { type: "http", url: "https://e.com/x" } },
  "http with no url": { name: "h2", config: { type: "http" } }, "sse with no url": { name: "h2b", config: { type: "sse" } }, "an ftp url": { name: "h3", config: { type: "sse", url: "ftp://x" } },
  "a bare scheme": { name: "h4", config: { type: "http", url: "http://" } }, "a url with a line break after the host": { name: "h5", config: { type: "http", url: "http://x\ny" } },
  "a url with a line break first": { name: "h6", config: { type: "http", url: "http://\nx" } }, "a number url": { name: "h7", config: { type: "http", url: 5 } },
  "a command that is a number": { name: "s1", config: { command: 5 } }, "an empty command": { name: "s1b", config: { command: "" } },
  "extra fields": { name: "s2", config: { command: "x", args: "notalist", env: 5, other: { a: 1 } } },
  "a full stdio server": { name: "s3", config: { type: "stdio", command: "y", args: ["a"], env: { K: "v" } } }, "a duplicate": { name: "s3", config: good }, "a duplicate by number": { name: 5, config: good },
  "an uppercase name sorts first": { name: "Zed", config: good }, "extra top-level fields": { name: "tl", config: good, other: 1 },
};
for (const [label, body] of Object.entries(bodies)) await post(label, body);
await sameSections("each accepted add is announced", Array(11).fill("mcp"));
await compare("needs login to add", P, "POST", { name: "q", config: good }, { login: false });
await compare("the list, sorted by name", P, "GET", undefined, { normalize: times });
await compare("the list needs login", P, "GET", undefined, { login: false });

// ---- read one
for (const name of ["s3", "5", "1", "nope", "s%33", "S3", "h1", "tn"]) await compare("get " + JSON.stringify(name), P + "/" + name);
await compare("get needs login", P + "/s3", "GET", undefined, { login: false });
await compare("get 'import' is a server name", P + "/import", "GET");

// ---- update
const put = (label, name, body, opts) => compare(label, P + "/" + name, "PUT", body, opts);
events.clear();
await put("a good update", "s3", { command: "z" });
await put("update with an http config", "s3", { type: "http", url: "http://e.com" });
await sameSections("updates are announced", ["mcp", "mcp"]);
await put("a null config", "s3", raw("null"));
await put("an array config", "s3", []);
await put("a number config", "s3", raw("5"));
await put("a bad type", "s3", { type: "x" });
await put("a config nested in a name", "s3", { config: { command: "z" } });
await put("malformed", "s3", raw("{"));
await put("empty", "s3", undefined);
await put("an unknown server", "nope", good);
await put("an unknown server with malformed json", "nope", raw("{"));
await put("an unknown server with null", "nope", raw("null"));
await put("an encoded name", "s%33", { command: "enc" });
await put("a numeric name", "5", { command: "five" });
await put("needs login", "s3", good, { login: false });
await compare("after the updates", P + "/s3");
await compare("after the numeric update", P + "/5");
await sameSections("refused updates announce nothing", ["mcp", "mcp"]);

// ---- import from ~/.claude.json
const write = (text) => writeFileSync(claudeJson, text);
const cases = {
  corrupt: "{", "no servers": "{}", "an empty list": '{"mcpServers":[]}', "a number": '{"mcpServers":5}', "zero": '{"mcpServers":0}', "a string": '{"mcpServers":"ab"}',
  "an empty string": '{"mcpServers":""}', null: '{"mcpServers":null}', false: '{"mcpServers":false}', "true": '{"mcpServers":true}', "top-level null": "null", "top-level list": "[]",
  "a mix": '{"mcpServers":{"n1":{"command":"a"},"s3":{"command":"dup"},"bad name":{"command":"a"},"n2":{"type":"http"},"n3":5,"n4":null,"n5":{"type":"http","url":"https://x.io"}}}',
  "a list of servers": '{"mcpServers":[{"command":"a"}]}', "an empty object": '{"mcpServers":{}}', "a byte order mark": "﻿" + '{"mcpServers":{"bom":{"command":"a"}}}',
};
for (const [label, content] of Object.entries(cases)) {
  write(content);
  await compare("preview: " + label, P + "/import/preview");
  await compare("import: " + label, P + "/import", "POST");
}
await compare("import needs login", P + "/import", "POST", undefined, { login: false });
await compare("preview needs login", P + "/import/preview", "GET", undefined, { login: false });
await compare("the list after the imports", P, "GET", undefined, { normalize: times });
await sameSections("imports are announced when they ran", Array(7).fill("mcp"));

// ---- remove
const names = ["n1", "n5", "s3", "5", "0", "c", "Zed", "tl"];
for (const name of names) await compare("delete " + name, P + "/" + name, "DELETE");
await compare("delete needs login", P + "/h1", "DELETE", undefined, { login: false });
await sameSections("removals are announced", Array(7).fill("mcp"));
await compare("delete again", P + "/n1", "DELETE");

// ---- the first read imports when the table is empty
const remaining = (await (await fetch("http://127.0.0.1:" + process.env.PPM_REF_PORT + P, { headers: { Authorization: "Bearer " + (await import("/contracts/basic-lib.mjs")).tokens.ts } })).json()).data.map((s) => s.name);
for (const name of remaining) await compare("empty the table: " + name, P + "/" + encodeURIComponent(name), "DELETE");
write('{"mcpServers":{"auto1":{"command":"a"},"auto2":{"type":"http","url":"https://a.io"},"bad name":{"command":"a"}}}');
await compare("the first read imports", P, "GET", undefined, { normalize: times });
await compare("and the second finds them", P, "GET", undefined, { normalize: times });
await sameSections("a read that imported announces nothing", Array(remaining.length).fill("mcp"));
write('{"mcpServers":"ab"}');
for (const name of ["auto1", "auto2"]) await compare("empty again: " + name, P + "/" + name, "DELETE");
await compare("a string of servers imports none", P, "GET", undefined, { normalize: times });
write('{"mcpServers":[{"command":"a"},{"type":"x"}]}');
await compare("a list of servers imports by position", P, "GET", undefined, { normalize: times });
events.close();
finish("basic-settings-mcp");
