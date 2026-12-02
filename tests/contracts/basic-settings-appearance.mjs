// Paired fixture: device name, the active theme, imported themes and keybinding overrides.
import { existsSync, readFileSync } from "node:fs";
import { compare, compareIds, call, check, finish, globalEvents } from "/contracts/basic-lib.mjs";

const raw = (text) => ({ raw: text, type: "application/json" });
const events = await globalEvents();
const settled = async () => { await Bun.sleep(300); };
const changes = (side) => events.out[side].filter((e) => e.type === "settings:changed").map((e) => e.section + (e.clientId ? "@" + e.clientId : ""));
const sameChanges = async (label, expected) => {
  await settled();
  const [a, b] = [changes("ts"), changes("rs")];
  check(label + " (" + JSON.stringify(a) + ")", JSON.stringify(a) === JSON.stringify(b) && JSON.stringify(a) === JSON.stringify(expected), { ts: a, rs: b, expected });
  events.clear();
};
const ids = (view) => JSON.parse(JSON.stringify(view).replace(/custom-[0-9a-f-]{36}/g, "custom-ID"));

const malformed = ["{", "[", '{"a":', '{"a"', "nope", "{not json", '{"a":1,}', "tru", '"abc', "{'a':1}", "1 2", '{"a":1} x', "}", "]", "undefined", "-", "01", "1.", "é", '{"a":1', "[1 2]", "{,}", "[,]", " ", "", '"\\x"'];

// ---- device name
await compare("device name starts unset in /info-free state: a good name", "/api/settings/device-name", "PUT", { device_name: "Desk" });
await compare("trimmed", "/api/settings/device-name", "PUT", { device_name: "   Laptop﻿ \n" });
await compare("blank saves empty", "/api/settings/device-name", "PUT", { device_name: "   " });
await compare("empty", "/api/settings/device-name", "PUT", { device_name: "" });
await compare("100 characters", "/api/settings/device-name", "PUT", { device_name: "x".repeat(100) });
await compare("101 characters", "/api/settings/device-name", "PUT", { device_name: "x".repeat(101) });
await compare("101 before trimming is fine", "/api/settings/device-name", "PUT", { device_name: " " + "x".repeat(100) });
await compare("50 emoji is 100 units", "/api/settings/device-name", "PUT", { device_name: "😀".repeat(50) });
await compare("51 emoji is 102 units", "/api/settings/device-name", "PUT", { device_name: "😀".repeat(51) });
await compare("a number", "/api/settings/device-name", "PUT", { device_name: 5 });
await compare("null name", "/api/settings/device-name", "PUT", { device_name: null });
await compare("no name", "/api/settings/device-name", "PUT", {});
await compare("an array body", "/api/settings/device-name", "PUT", []);
await compare("a string body", "/api/settings/device-name", "PUT", raw('"x"'));
await compare("a number body", "/api/settings/device-name", "PUT", raw("5"));
await compare("a boolean body", "/api/settings/device-name", "PUT", raw("true"));
await compare("a null body", "/api/settings/device-name", "PUT", raw("null"));
for (const text of malformed) await compare("malformed " + JSON.stringify(text), "/api/settings/device-name", "PUT", raw(text));
await compare("extra fields are ignored", "/api/settings/device-name", "PUT", { device_name: "Extra", other: 1 });
await compare("needs login", "/api/settings/device-name", "PUT", { device_name: "Desk" }, { login: false });
await sameChanges("a device name is announced to nobody", []);

// ---- the active theme
await compare("default theme", "/api/settings/theme");
await compare("set a theme", "/api/settings/theme", "PUT", { style: "slate", mode: "dark" });
await sameChanges("a theme change is announced", ["theme"]);
await compare("the theme shows", "/api/settings/theme");
await compare("with a custom theme id", "/api/settings/theme", "PUT", { style: "custom", mode: "light", customThemeId: "custom-abc" });
await compare("a custom id that is no string is dropped", "/api/settings/theme", "PUT", { style: "slate", mode: "system", customThemeId: 5 });
await compare("extra fields are dropped", "/api/settings/theme", "PUT", { style: "slate", mode: "system", other: true });
await compare("style keeps its spaces", "/api/settings/theme", "PUT", { style: " slate ", mode: "dark" });
await compare("blank style", "/api/settings/theme", "PUT", { style: "  ", mode: "dark" });
await compare("empty style", "/api/settings/theme", "PUT", { style: "", mode: "dark" });
await compare("no style", "/api/settings/theme", "PUT", { mode: "dark" });
await compare("style a number", "/api/settings/theme", "PUT", { style: 5, mode: "dark" });
await compare("bad mode", "/api/settings/theme", "PUT", { style: "slate", mode: "night" });
await compare("mode in capitals", "/api/settings/theme", "PUT", { style: "slate", mode: "Dark" });
await compare("no mode", "/api/settings/theme", "PUT", { style: "slate" });
await compare("mode an array", "/api/settings/theme", "PUT", { style: "slate", mode: ["dark"] });
await compare("an array body", "/api/settings/theme", "PUT", []);
await compare("a string body", "/api/settings/theme", "PUT", raw('"x"'));
await compare("a number body", "/api/settings/theme", "PUT", raw("5"));
await compare("a null body", "/api/settings/theme", "PUT", raw("null"));
for (const text of malformed.slice(0, 12)) await compare("malformed " + JSON.stringify(text), "/api/settings/theme", "PUT", raw(text));
await compare("the refusals changed nothing", "/api/settings/theme");
await sameChanges("refused theme writes announce nothing; the accepted four do", ["theme", "theme", "theme", "theme"]);
await call("ts", "/api/settings/theme", "PUT", { style: "aurora", mode: "system" }, { headers: { "x-ppm-settings-client": "page-12345678" } });
await call("rs", "/api/settings/theme", "PUT", { style: "aurora", mode: "system" }, { headers: { "x-ppm-settings-client": "page-12345678" } });
await sameChanges("the writing page is named", ["theme@page-12345678"]);
await call("ts", "/api/settings/theme", "PUT", { style: "aurora", mode: "system" }, { headers: { "x-ppm-settings-client": "short" } });
await call("rs", "/api/settings/theme", "PUT", { style: "aurora", mode: "system" }, { headers: { "x-ppm-settings-client": "short" } });
await sameChanges("a malformed page id is not named", ["theme"]);
await compare("needs login", "/api/settings/theme", "PUT", { style: "slate", mode: "dark" }, { login: false });
await compare("reading needs login", "/api/settings/theme", "GET", undefined, { login: false });

// ---- keybindings
await compare("no overrides", "/api/settings/keybindings");
await compare("set two", "/api/settings/keybindings", "PUT", { "editor.save": "Ctrl+S", "chat.send": "Ctrl+Enter" });
await sameChanges("keybinding change announced", ["keybindings"]);
await compare("merge one and reset one", "/api/settings/keybindings", "PUT", { "chat.send": null, "tab.next": "Ctrl+Tab" });
await compare("reset an action that is not set", "/api/settings/keybindings", "PUT", { nothing: null });
await compare("any value is kept: number", "/api/settings/keybindings", "PUT", { n: 5 });
await compare("any value is kept: object", "/api/settings/keybindings", "PUT", { o: { a: [1, 2] } });
await compare("any value is kept: boolean and empty string", "/api/settings/keybindings", "PUT", { b: false, e: "" });
await compare("__proto__ is no key", "/api/settings/keybindings", "PUT", raw('{"__proto__":"x","k":"v"}'));
await compare("an empty body", "/api/settings/keybindings", "PUT", {});
await compare("an array body is its positions", "/api/settings/keybindings", "PUT", ["a", null, "c"]);
await compare("a string body is its characters", "/api/settings/keybindings", "PUT", raw('"xy"'));
await compare("a number body", "/api/settings/keybindings", "PUT", raw("5"));
await compare("a boolean body", "/api/settings/keybindings", "PUT", raw("true"));
await compare("a null body", "/api/settings/keybindings", "PUT", raw("null"));
for (const text of malformed.slice(0, 12)) await compare("malformed " + JSON.stringify(text), "/api/settings/keybindings", "PUT", raw(text));
await compare("read back", "/api/settings/keybindings");
await compare("needs login", "/api/settings/keybindings", "PUT", { a: "b" }, { login: false });
events.clear();

// ---- imported themes
await compare("no imported themes", "/api/settings/themes");
const vs = (extra = {}) => ({ name: "Mine", type: "dark", colors: { "editor.background": "#101010" }, ...extra });
const post = (label, body, opts = {}) => compare(label, "/api/settings/themes", "POST", body, { normalize: ids, ...opts });
const json = (value, extra = {}) => post("json " + JSON.stringify(value).slice(0, 60), { source: "json", value: typeof value === "string" ? value : JSON.stringify(value), ...extra });

await json({});
await sameChanges("an import is announced", ["themes"]);
await json(vs());
await json(vs({ type: "light" }));
await json(vs({ type: "other" }));
await json({ type: "light", colors: { foreground: " #abc ", "editor.background": "hsl(10, 20%, 30%)", focusBorder: "rgba(1,2,3,0.5)", "button.foreground": "red" } });
await json({ colors: { "editor.background": "url(x)", "sideBar.background": "red; x", "panel.border": "#12", "sideBar.border": "#123456789", foreground: "RGB(1,2,3)", "descriptionForeground": "rgb()", disabledForeground: "x".repeat(21) } });
await json({ colors: { "editor.background": "NotAColorName", "focusBorder": "#12345678", "button.background": "hsla(1 2% 3% / 4%)", "terminalCursor.foreground": "rgb(1;2)" } });
await json({ colors: { "editor.background": 5, "focusBorder": null, "button.background": ["#fff"] } });
await json({ colors: [] });
await json({ colors: "nope" });
await json({ colors: { "editor.background": "expression", "focusBorder": "javascript:x", "button.background": "a@b", "charts.green": "\\red", "charts.red": "<red>", "charts.blue": "{x}" } });
await json({ colors: { "editor.background": "#ABCDEF", "list.activeSelectionBackground": "rgba(0,0,0,.5)" } });
await json({ tokenColors: [{ scope: ["a", "b", ""], settings: { foreground: "#ff0000", fontStyle: "bold italic" } }, { scope: "c", settings: { fontStyle: "BOLD" } }, { scope: "d", settings: { foreground: "red" } }, { scope: "e", settings: { foreground: "bad;" } }, { scope: 5, settings: { foreground: "#fff" } }, { scope: ["x".repeat(81), "y".repeat(80)], settings: { foreground: "#fff" } }, { settings: { foreground: "#fff" } }, "text", 5, []] });
await json({ tokenColors: [{ scope: Array.from({ length: 205 }, (_, i) => "s" + i), settings: { foreground: "#0f0" } }] });
await json({ tokenColors: Array.from({ length: 1100 }, (_, i) => ({ scope: "t" + i, settings: { foreground: "#0f0" } })) });
await json({ tokenColors: [null] });
await json({ tokenColors: "nope" });
await json({ tokenColors: [{ scope: "z", settings: null }, { scope: "w", settings: { fontStyle: 5 } }, { scope: "v", settings: { fontStyle: "a".repeat(25) } }, { scope: "u", settings: { fontStyle: "a".repeat(24) } }] });
await json(vs({ name: "ignored" }), { name: "Hint !!! name_with.stuff-9" });
await json(vs(), { name: "  padded  " });
await json(vs(), { name: "" });
await json(vs(), { name: "###" });
await json(vs(), { name: null });
await json(vs(), { name: 5 });
await json(vs(), { name: "n".repeat(70) });
await json(vs({ name: "Own name é" }));
await json(vs({ name: 7 }));
await json(vs({ name: "x".repeat(70) + " " }));
await json("5");
await json("null");
await json("[]");
await json('"text"');
await json("true");
await json("{");
await json("nope");
await json("  {}  ");
await post("upload source", { source: "upload", value: JSON.stringify(vs()) });
await post("a big json is refused", { source: "json", value: JSON.stringify(vs({ pad: "x".repeat(5 * 1024 * 1024 + 10) })) });
await post("a json just under the limit", { source: "json", value: JSON.stringify(vs({ pad: "x".repeat(5 * 1024 * 1024 - 300) })) });
await post("no source", { value: "{}" });
await post("bad source", { source: "file", value: "{}" });
await post("source a number", { source: 1, value: "{}" });
await post("source in capitals", { source: "JSON", value: "{}" });
await post("no value", { source: "json" });
await post("empty value", { source: "json", value: "" });
await post("value a number", { source: "json", value: 5 });
await post("value an object", { source: "json", value: {} });
await post("an array body", []);
await post("a string body", raw('"x"'));
await post("a null body", raw("null"));
for (const text of malformed.slice(0, 12)) await post("malformed " + JSON.stringify(text), raw(text));
for (const source of ["url", "vsix"]) {
  for (const value of ["not a url", "http://example.com/x.json", "ftp://a/b", "https://127.0.0.1/x", "https://10.1.2.3/", "https://0x7f.1/", "https://172.20.0.1/x", "https://192.168.1.1/x", "https://169.254.169.254/latest", "https://100.64.0.1/x", "https://224.0.0.1/x", "https://0.0.0.0/x", "https://localhost/x", "https://127.1/x", "https://blocked-host.example.test/midnight.json"]) {
    await post(source + " " + value, { source, value });
  }
}

// ---- remote URL and VSIX theme import (local synthetic HTTPS peer, no real internet)
await settled();
events.clear();
await post("url json theme", { source: "url", value: "https://themes.example.test/midnight.json" });
await sameChanges("url json import is announced", ["themes"]);
await post("url json theme with name hint", { source: "url", value: "https://themes.example.test/midnight.json", name: "Pinned Remote" });
await post("url json theme with utf-8 bom", { source: "url", value: "https://themes.example.test/bom.json" });
await post("url follows up to 3 redirects across hosts", { source: "url", value: "https://themes.example.test/redirect-1" });
await post("url refuses 4th redirect", { source: "url", value: "https://themes.example.test/redirect-too-many" });
await post("url refuses redirect without location", { source: "url", value: "https://themes.example.test/redirect-no-loc" });
await post("url refuses redirect to http", { source: "url", value: "https://themes.example.test/redirect-http" });
await post("url refuses redirect to loopback ip", { source: "url", value: "https://themes.example.test/redirect-loopback" });
await post("url refuses redirect to blocked host", { source: "url", value: "https://themes.example.test/redirect-blocked-host" });
await post("url refuses 404", { source: "url", value: "https://themes.example.test/missing" });
await post("url refuses invalid json body", { source: "url", value: "https://themes.example.test/bad.json" });
await post("url refuses json over 5 MB", { source: "url", value: "https://themes.example.test/big-json.json" });
await post("url refuses streamed body over 20 MB", { source: "url", value: "https://themes.example.test/too-large.vsix" });
await post("vsix refuses content-length body over 20 MB", { source: "vsix", value: "https://themes.example.test/too-large-cl.vsix" });

await settled();
events.clear();
await post("vsix imports multiple themes and skips malformed/traversal entries", { source: "vsix", value: "https://themes.example.test/pack.vsix" });
await sameChanges("multi-theme vsix import announces themes once", ["themes"]);
await post("vsix prefixes theme labels when name hint is given", { source: "vsix", value: "https://themes.example.test/pack.vsix", name: "Pack!" });
await post("vsix ignores empty name hint", { source: "vsix", value: "https://themes.example.test/pack.vsix", name: "" });
await post("url auto-detects .vsix suffix with query", { source: "url", value: "https://themes.example.test/pack.vsix?dl=1" });
await post("url auto-detects application/zip content-type", { source: "url", value: "https://themes.example.test/zip-by-ct" });
await post("url auto-detects vspackage url", { source: "url", value: "https://themes.example.test/vspackage" });
await post("url auto-detects .vsix on redirect finalUrl", { source: "url", value: "https://themes.example.test/redirect-to-vsix" });

await settled();
events.clear();
await post("vsix refuses missing package.json", { source: "vsix", value: "https://themes.example.test/no-pkg.vsix" });
await post("vsix refuses empty contributes.themes", { source: "vsix", value: "https://themes.example.test/no-themes.vsix" });
await post("vsix refuses path traversal entry", { source: "vsix", value: "https://themes.example.test/traversal.vsix" });
await post("vsix refuses entry count over 500", { source: "vsix", value: "https://themes.example.test/flood.vsix" });
await post("vsix refuses declared zip bomb over 50 MB", { source: "vsix", value: "https://themes.example.test/bomb-declared.vsix" });
await post("vsix refuses single entry over 5 MB", { source: "vsix", value: "https://themes.example.test/oversized-pkg.vsix" });
await post("vsix refuses archive with no readable themes", { source: "vsix", value: "https://themes.example.test/unreadable.vsix" });
const badZip = await Promise.all(["ts", "rs"].map((side) => call(side, "/api/settings/themes", "POST", { source: "vsix", value: "https://themes.example.test/not-a-zip.vsix" })));
check("vsix refuses non-zip payload on both servers", badZip[0].status === 400 && badZip[1].status === 400 && badZip[0].body?.ok === false && badZip[1].body?.ok === false, { ts: badZip[0], rs: badZip[1] });
await sameChanges("refused vsix imports announce nothing", []);
const symlinkRs = await call("rs", "/api/settings/themes", "POST", { source: "vsix", value: "https://themes.example.test/symlink.vsix" });
check("rust refuses symlink entry in vsix", symlinkRs.status === 400 && symlinkRs.body?.error === "Unsafe symlink entry: extension/themes/link.json", symlinkRs);
for (const ipv6 of ["https://[::1]/x", "https://[::ffff:127.0.0.1]/x", "https://[fe80::1]/x", "https://[fc00::1]/x"]) {
  const rs6 = await call("rs", "/api/settings/themes", "POST", { source: "url", value: ipv6 });
  check("rust refuses blocked ipv6 literal " + ipv6, rs6.status === 400 && rs6.body?.error === "Blocked IP address", rs6);
}
const wrongCert = await Promise.all(["ts", "rs"].map((side) => call(side, "/api/settings/themes", "POST", { source: "url", value: "https://wrong-cert.example.test/midnight.json" })));
check("both servers reject mismatched TLS cert on origin hostname", wrongCert[0].status === 400 && wrongCert[1].status === 400 && wrongCert[0].body?.ok === false && wrongCert[1].body?.ok === false, { ts: wrongCert[0], rs: wrongCert[1] });
const forbiddenConnects = existsSync("/scratch/theme-peer-forbidden")
  ? readFileSync("/scratch/theme-peer-forbidden", "utf8").split("\n").map((s) => s.trim()).filter(Boolean)
  : [];
const ssrfConnects = forbiddenConnects.filter((h) => !/^(registry\.npmjs\.org|github\.com|api\.github\.com):443$/i.test(h));
check("proxy saw zero SSRF or unexpected CONNECT attempts", ssrfConnects.length === 0, { forbiddenConnects, ssrfConnects });
const seenConnects = existsSync("/scratch/theme-peer-connects.log")
  ? readFileSync("/scratch/theme-peer-connects.log", "utf8").split("\n").map((s) => s.trim()).filter(Boolean)
  : [];
check(
  "rust bound proxied CONNECT destinations to validated IPs on both origin and redirected hops",
  seenConnects.includes("198.51.100.10:443") && seenConnects.includes("198.51.100.20:443"),
  { seenConnects },
);
await post("needs login", { source: "json", value: "{}" }, { login: false });
await compare("the list, oldest first", "/api/settings/themes", "GET", undefined, { normalize: ids });
const kinds = (r) => r.body.data.themes?.[0]?.id;
const first = await Promise.all(["ts", "rs"].map((side) => call(side, "/api/settings/themes", "POST", { source: "json", value: JSON.stringify(vs({ name: "Rename me" })) })));
const target = { ts: kinds(first[0]), rs: kinds(first[1]) };
await settled();
events.clear();
const rename = (label, body, opts = {}) => compareIds(label, target, (id) => "/api/settings/themes/" + id, "PATCH", body, { normalize: ids, ...opts });
await rename("rename", { name: "New name" });
await sameChanges("a rename is announced", ["themes"]);
await rename("rename with symbols", { name: "A/B*C" });
await rename("rename to nothing", { name: "" });
await rename("rename with no name", {});
await rename("rename with a number", { name: 5 });
await rename("rename to a long name", { name: "r".repeat(100) });
await rename("an array body", []);
await rename("a string body", raw('"x"'));
await rename("a null body", raw("null"));
await rename("malformed", raw("{"));
await rename("needs login", { name: "x" }, { login: false });
for (const id of ["precision-dark", "aurora", "custom", "custom-"]) {
  await compare("rename " + id, "/api/settings/themes/" + id, "PATCH", { name: "x" });
}
await compare("rename a built-in with bad json is still the id's refusal", "/api/settings/themes/slate", "PATCH", raw("{"));
await compare("rename an unknown custom theme", "/api/settings/themes/custom-nope", "PATCH", { name: "x" });
await compare("rename an unknown custom theme with a null body", "/api/settings/themes/custom-nope", "PATCH", raw("null"));
await compare("an encoded id", "/api/settings/themes/custom-%41", "PATCH", { name: "x" });
await sameChanges("refused renames announce nothing; the seven accepted ones do", ["themes", "themes", "themes", "themes", "themes", "themes", "themes"]);
await compare("the renamed theme", "/api/settings/themes", "GET", undefined, { normalize: (v) => ids({ ...v, body: { ...v.body, data: v.body.data.filter((t) => /Rename|New|A.?B|r{20}/.test(t.name) || t.name === "Imported Theme").map((t) => ({ name: t.name })) } }) });
const remove = (label, opts = {}) => compareIds(label, target, (id) => "/api/settings/themes/" + id, "DELETE", undefined, { normalize: ids, ...opts });
await remove("delete needs login", { login: false });
events.clear();
await remove("delete");
await sameChanges("a removal is announced", ["themes"]);
await remove("delete again");
for (const id of ["precision-dark", "aurora", "custom", "custom-nope"]) await compare("delete " + id, "/api/settings/themes/" + id, "DELETE");
await sameChanges("refused removals announce nothing", []);
await compare("the list after the delete", "/api/settings/themes", "GET", undefined, { normalize: (v) => ids({ ...v, body: { ...v.body, data: v.body.data.map((t) => t.name) } }) });
events.close();
finish("basic-settings-appearance");
