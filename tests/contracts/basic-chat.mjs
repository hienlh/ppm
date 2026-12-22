// Paired fixture: the chat routes that work on one chat's files or answer without a provider call:
// models, prewarm, slash cache, debug, account, cancel, side question, the transcript's images and uploads.
import { mkdirSync, existsSync, appendFileSync, readFileSync, writeFileSync, statSync, utimesSync } from "node:fs";
import { basename } from "node:path";
import { compare, compareIds, compareSides, call, check, finish, turn, maskPaths, HOMES } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/basic-chat/ts/proj", rs: "/scratch/basic-chat/rs/proj" };
const others = { ts: "/scratch/basic-chat/ts/other", rs: "/scratch/basic-chat/rs/other" };
for (const p of [...Object.values(roots), ...Object.values(others)]) mkdirSync(p, { recursive: true });
maskPaths("/scratch/basic-chat/ts/", "/scratch/basic-chat/rs/");
maskPaths("-scratch-basic-chat-ts-", "-scratch-basic-chat-rs-");
maskPaths(HOMES.ts + "/", HOMES.rs + "/");
const statusOnly = ({ status, type }) => ({ status, type });
// ppm-rs lists the Claude models in the order its CLI reported them (ppm/237), TS in its table's: the same rows either way.
const byModel = (r) => (Array.isArray(r.body?.data) ? { ...r, body: { ...r.body, data: [...r.body.data].sort((a, b) => String(a.value).localeCompare(String(b.value))) } } : r);
const raw = (text) => ({ raw: text, type: "application/json" });
const c = "/api/project/proj/chat";
const slugOf = (side) => roots[side].replace(/[^a-zA-Z0-9]/g, "-");
const file = (side, id) => "/scratch/home/.claude/projects/" + slugOf(side) + "/" + id + ".jsonl";

await compareSides("add project", "/api/projects", "POST", { ts: { path: roots.ts, name: "proj" }, rs: { path: roots.rs, name: "proj" } }, { normalize: statusOnly });
await compareSides("add the other project", "/api/projects", "POST", { ts: { path: others.ts, name: "other" }, rs: { path: others.rs, name: "other" } }, { normalize: statusOnly });

const make = async (project) => {
  const ids = {};
  for (const side of ["ts", "rs"]) ids[side] = (await call(side, "/api/project/" + project + "/chat/sessions", "POST", { providerId: "claude", title: "Chat" })).body.data.id;
  return ids;
};
const one = await make("proj");
for (const side of ["ts", "rs"]) await turn(side, "proj", one[side], "hello");
await Bun.sleep(3000);
const foreign = await make("other");
for (const side of ["ts", "rs"]) await turn(side, "other", foreign[side], "hello");

// ---- slash cache, prewarm, models
await compare("slash cache", c + "/slash-items/cache", "DELETE");
await compare("slash cache of an unknown project", "/api/project/nope/chat/slash-items/cache", "DELETE");
await compare("slash cache needs login", c + "/slash-items/cache", "DELETE", undefined, { login: false });
await compare("prewarm", c + "/prewarm", "POST", {});
await compare("prewarm with settings", c + "/prewarm", "POST", { providerId: "claude", model: "claude-opus-5-5", effort: "high", thinking: true, permissionMode: "plan" });
await compare("prewarm with a provider that does not exist", c + "/prewarm", "POST", { providerId: "nope" });
await compare("prewarm with invalid json", c + "/prewarm", "POST", raw("{"));
await compare("prewarm with no body", c + "/prewarm", "POST");
await compare("prewarm in an unknown project", "/api/project/nope/chat/prewarm", "POST", {}, { normalize: statusOnly });
await compare("claude models", c + "/providers/claude/models", "GET", undefined, { normalize: byModel });
await compare("an unknown provider's models", c + "/providers/nope/models");
await compare("codex models", c + "/providers/codex/models", "GET", undefined, { normalize: statusOnly });
await compare("models in an unknown project", "/api/project/nope/chat/providers/claude/models");
await compare("models need login", c + "/providers/claude/models", "GET", undefined, { login: false });

// ---- debug
const debugView = ({ status, body }) => ({ status, body: body?.data ? { ...body.data, jsonlSizeBytes: typeof body.data.jsonlSizeBytes, jsonlLines: typeof body.data.jsonlLines, ppmSessionId: undefined, sdkSessionId: undefined, sessionId: undefined, jsonlPath: body.data.jsonlPath?.replace(/[0-9a-f-]{36}/, "ID") } : body });
await compareIds("debug", one, (id) => c + "/sessions/" + id + "/debug", "GET", undefined, { normalize: debugView });
await compareIds("debug names the session", one, (id) => c + "/sessions/" + id + "/debug", "GET", undefined, { normalize: ({ body }) => ({ ids: [body.data.ppmSessionId, body.data.sdkSessionId, body.data.sessionId] }) });
await compare("debug of an id that is no chat", c + "/sessions/not-a-chat/debug", "GET", undefined, { normalize: debugView });
await compare("debug in an unknown project", "/api/project/nope/chat/sessions/x/debug");
await compareIds("debug of another project's chat", foreign, (id) => c + "/sessions/" + id + "/debug", "GET", undefined, { normalize: debugView });
{
  const lines = ["ts", "rs"].map((side) => readFileSync(file(side, one[side]), "utf8").split("\n").filter(Boolean).length);
  const reported = await Promise.all(["ts", "rs"].map(async (side) => (await call(side, c + "/sessions/" + one[side] + "/debug")).body.data.jsonlLines));
  check("debug counts the lines of the file", reported[0] === lines[0] && reported[1] === lines[1], { lines, reported });
}

// ---- account
await compareIds("account without a body", one, (id) => c + "/sessions/" + id + "/account", "PUT");
await compareIds("account with an empty id", one, (id) => c + "/sessions/" + id + "/account", "PUT", { accountId: "" });
await compareIds("account with null", one, (id) => c + "/sessions/" + id + "/account", "PUT", { accountId: null });
await compareIds("account with zero", one, (id) => c + "/sessions/" + id + "/account", "PUT", { accountId: 0 });
await compareIds("account with an unknown id", one, (id) => c + "/sessions/" + id + "/account", "PUT", { accountId: "nobody" });
await compareIds("account with a number", one, (id) => c + "/sessions/" + id + "/account", "PUT", { accountId: 5 });
await compareIds("account with invalid json", one, (id) => c + "/sessions/" + id + "/account", "PUT", raw("{"));
await compareIds("account with a null body", one, (id) => c + "/sessions/" + id + "/account", "PUT", raw("null"), { normalize: ({ status }) => ({ status }) });
await compare("account for an id that is no chat", c + "/sessions/not-a-chat/account", "PUT", { accountId: "x" });
await compare("account in an unknown project", "/api/project/nope/chat/sessions/x/account", "PUT", { accountId: "x" });

// ---- cancel
await compareIds("cancel an idle chat", one, (id) => c + "/sessions/" + id + "/cancel", "POST");
await compare("cancel an id that is no chat", c + "/sessions/not-a-chat/cancel", "POST");
await compareIds("cancel another project's chat", foreign, (id) => c + "/sessions/" + id + "/cancel", "POST");
await compare("cancel in an unknown project", "/api/project/nope/chat/sessions/x/cancel", "POST");
await compareIds("cancel needs login", one, (id) => c + "/sessions/" + id + "/cancel", "POST", undefined, { login: false });
{
  const two = await make("proj");
  const slow = { ts: false, rs: false };
  const live = {};
  for (const side of ["ts", "rs"]) live[side] = turn(side, "proj", two[side], "slow fixture answer", { onFrame: (f) => { if (f.type === "text") slow[side] = true; } });
  for (let i = 0; i < 100 && !(slow.ts && slow.rs); i++) await Bun.sleep(50);
  await compareIds("cancel a turn in flight", two, (id) => c + "/sessions/" + id + "/cancel", "POST");
  const ended = await Promise.all(Object.values(live).map((p) => p.then((r) => r.frames.at(-1).type, () => "closed")));
  check("the cancelled turn ends on both", ended.every((t) => t === "done" || t === "closed"), ended);
  await Bun.sleep(300);
  await compare("nothing runs after the cancel", c + "/sessions/running");
}

// ---- side question
await compareIds("side question with no body", one, (id) => c + "/sessions/" + id + "/side-question", "POST");
await compareIds("side question with a blank question", one, (id) => c + "/sessions/" + id + "/side-question", "POST", { question: "   " });
await compareIds("side question with a number", one, (id) => c + "/sessions/" + id + "/side-question", "POST", { question: 5 });
await compareIds("side question too long", one, (id) => c + "/sessions/" + id + "/side-question", "POST", { question: "x".repeat(8001) });
await compareIds("side question of 8000 characters", one, (id) => c + "/sessions/" + id + "/side-question", "POST", { question: "x".repeat(8000) }, { normalize: statusOnly });
await compareIds("side question padded with blanks", one, (id) => c + "/sessions/" + id + "/side-question", "POST", { question: "  " + "x".repeat(8000) + "  " }, { normalize: statusOnly });
await compareIds("side question with invalid json", one, (id) => c + "/sessions/" + id + "/side-question", "POST", raw("{"));
await compare("side question for an id that is no chat", c + "/sessions/not-a-chat/side-question", "POST", { question: "why" }, { normalize: statusOnly });
await compare("side question in an unknown project", "/api/project/nope/chat/sessions/x/side-question", "POST", { question: "why" });

// ---- images in the transcript
const png = (w, h, pad) => {
  const head = Buffer.alloc(24);
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).copy(head, 0);
  head.writeUInt32BE(13, 8);
  head.write("IHDR", 12, "latin1");
  head.writeUInt32BE(w, 16);
  head.writeUInt32BE(h, 20);
  return Buffer.concat([head, Buffer.alloc(pad, 7)]).toString("base64");
};
const img = (w, h, pad) => ({ type: "image", source: { type: "base64", media_type: "image/png", data: png(w, h, pad) } });
const synthetic = [
  { type: "user", synthetic: "tool-big", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: [img(2500, 10, 3000), { type: "text", text: "kept" }] }] } },
  { type: "user", synthetic: "tool-small", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t2", content: [img(10, 10, 100)] }] } },
  { type: "user", synthetic: "attach-big", message: { role: "user", content: [{ type: "text", text: "see" }, img(2000, 5, 500)] } },
  { type: "user", synthetic: "attach-small", message: { role: "user", content: [img(40, 40, 2200)] } },
  { type: "user", synthetic: "tool-edge", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t3", content: [img(1999, 1999, 10)] }] } },
];
const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
const syntheticOf = (side, id) => canon( readFileSync(file(side, id), "utf8").split("\n").filter(Boolean).map((l) => { try { return JSON.parse(l); } catch { return null; } }).filter((r) => r?.synthetic));
const audit = (r) => ({ status: r.status, body: r.body });
await compareIds("images of a chat with none", one, (id) => c + "/sessions/" + id + "/images", "GET", undefined, { normalize: audit });
await compare("images of an id that is no chat", c + "/sessions/not-a-chat/images");
await compare("images with an id that cannot be a file name", c + "/sessions/a.b/images");
await compare("images with a short id", c + "/sessions/abc/images");
await compare("images in an unknown project", "/api/project/nope/chat/sessions/x/images");
for (const side of ["ts", "rs"]) for (const r of synthetic) appendFileSync(file(side, one[side]), JSON.stringify(r) + "\n");
await compareIds("images found", one, (id) => c + "/sessions/" + id + "/images", "GET", undefined, { normalize: audit });
await compareIds("strip refuses another project's chat? (any project reaches it)", foreign, (id) => c + "/sessions/" + id + "/images/strip", "POST", {}, { normalize: audit });
const snapshot = (id) => ({ ts: syntheticOf("ts", id.ts), rs: syntheticOf("rs", id.rs) });
const before = snapshot(one);
check("both started from the same records", JSON.stringify(before.ts) === JSON.stringify(before.rs));
await compareIds("strip oversized in tool results", one, (id) => c + "/sessions/" + id + "/images/strip", "POST", {}, { normalize: audit });
{
  const after = snapshot(one);
  check("the stripped transcripts agree", JSON.stringify(after.ts) === JSON.stringify(after.rs), after);
  check("only the oversized tool image went", JSON.stringify(after.ts[0].message.content[0].content[0]) === JSON.stringify({ text: "[image · 3KB]", type: "text" }) && after.ts[1].message.content[0].content[0].type === "image", after.ts[0]);
}
await compareIds("images after the strip", one, (id) => c + "/sessions/" + id + "/images", "GET", undefined, { normalize: audit });
const mtimes = () => ["ts", "rs"].map((side) => statSync(file(side, one[side])).mtimeMs);
const m0 = mtimes();
await Bun.sleep(20);
await compareIds("strip again finds nothing", one, (id) => c + "/sessions/" + id + "/images/strip", "POST", {}, { normalize: audit });
check("a strip that removes nothing leaves the file alone", JSON.stringify(mtimes()) === JSON.stringify(m0));
await compareIds("strip with includeAttachments", one, (id) => c + "/sessions/" + id + "/images/strip", "POST", { includeAttachments: true }, { normalize: audit });
{
  const after = snapshot(one);
  check("the oversized attachment went, the small one stayed", after.ts[2].message.content[1].type === "text" && after.ts[3].message.content[0].type === "image" && JSON.stringify(after.ts) === JSON.stringify(after.rs), after);
}
await compareIds("strip includeAttachments as a string is ignored", one, (id) => c + "/sessions/" + id + "/images/strip", "POST", { includeAttachments: "true", mode: "all" }, { normalize: audit });
await compareIds("strip all", one, (id) => c + "/sessions/" + id + "/images/strip", "POST", { mode: "all" }, { normalize: audit });
await compareIds("strip all with attachments", one, (id) => c + "/sessions/" + id + "/images/strip", "POST", { mode: "all", includeAttachments: true }, { normalize: audit });
{
  const after = snapshot(one);
  check("nothing but placeholders remain", after.ts.every((r) => !JSON.stringify(r).includes('"type":"image"')) && JSON.stringify(after.ts) === JSON.stringify(after.rs), after);
}
await compareIds("strip with invalid json", one, (id) => c + "/sessions/" + id + "/images/strip", "POST", raw("{"), { normalize: audit });
await compare("strip an id that is no chat", c + "/sessions/not-a-chat/images/strip", "POST", {});
await compare("strip with a short id", c + "/sessions/abc/images/strip", "POST", {});
await compare("strip in an unknown project", "/api/project/nope/chat/sessions/x/images/strip", "POST", {});
{
  const two = await make("proj");
  const slow = { ts: false, rs: false };
  const live = {};
  for (const side of ["ts", "rs"]) live[side] = turn(side, "proj", two[side], "slow fixture answer", { onFrame: (f) => { if (f.type === "text") slow[side] = true; } });
  for (let i = 0; i < 100 && !(slow.ts && slow.rs); i++) await Bun.sleep(50);
  // The first streamed text does not mean the transcript is on disk yet: the CLI appends it a moment later, and until then the images
  // route (it locates the transcript) answers 404 on whichever side is slower. Wait for each side to be able to read it; the compare
  // below still demands equal answers, so a side that never gets there fails it.
  for (const side of ["ts", "rs"]) {
    let r = await call(side, c + "/sessions/" + two[side] + "/images");
    for (let polls = 0; polls < 100 && r.status === 404; polls++) { await Bun.sleep(50); r = await call(side, c + "/sessions/" + two[side] + "/images"); }
    check("the running chat's transcript becomes readable on " + side + " (not 404 for 5 s, not a 500)", r.status === 200, r.status);
  }
  // 409 on both: the strip is refused only while the turn runs, so a wait that outlasted the answer fails here instead of passing unnoticed.
  await compareIds("strip a running chat is refused", two, (id) => c + "/sessions/" + id + "/images/strip", "POST", {}, { expectStatus: 409 });
  await compareIds("images of a running chat are still read", two, (id) => c + "/sessions/" + id + "/images", "GET", undefined, { normalize: statusOnly, expectStatus: 200 });
  await compareIds("stop it", two, (id) => c + "/sessions/" + id + "/cancel", "POST");
  await Promise.allSettled(Object.values(live));
}

// ---- uploads
const form = (...parts) => {
  const fd = new FormData();
  for (const [key, value, name, type] of parts) fd.append(key, name === undefined ? value : new File([value], name, type ? { type } : undefined));
  return fd;
};
const uploaded = (r) => ({
  status: r.status,
  type: r.type,
  body: Array.isArray(r.body?.data)
    ? r.body.data.map((x) => ({ ...x, path: String(x.path).replace(/\/[0-9a-f]{8}-/, "/ID-"), voiceReceipt: x.voiceReceipt ? (/^\d{13}\.[A-Za-z0-9_-]{43}$/.test(x.voiceReceipt) ? "receipt" : "BAD:" + x.voiceReceipt) : undefined }))
    : r.body,
});
await compare("upload nothing", c + "/upload", "POST", {}, { normalize: uploaded });
await compare("upload an empty form", c + "/upload", "POST", form(["other", "x"]), { normalize: uploaded });
await compare("upload a text file", c + "/upload", "POST", form(["files", "hello", "note.txt", "text/plain"]), { normalize: uploaded });
await compare("upload a png", c + "/upload", "POST", form(["files", Buffer.from(png(4, 4, 50), "base64"), "pic.png", "image/png"]), { normalize: uploaded });
await compare("upload a file with no type", c + "/upload", "POST", form(["files", "bytes", "blob.bin"]), { normalize: uploaded });
await compare("upload a name with odd characters", c + "/upload", "POST", form(["files", "x", "my file (1)/é?.txt", "text/plain"]), { normalize: uploaded });
await compare("upload a name made only of dots", c + "/upload", "POST", form(["files", "x", "..", "text/plain"]), { normalize: uploaded });
await compare("upload a name with spaces only", c + "/upload", "POST", form(["files", "x", "   ", "text/plain"]), { normalize: uploaded });
for (const [label, name] of [["dots", "..."], ["a hidden name", ".hidden"], ["a trailing dot", "a."], ["a leading space", " a"], ["a trailing space", "x "], ["one dot", "."], ["no extension", "README"], ["unicode only", "é.txt"], ["a backslash", "a\\b.txt"]]) await compare("upload a name that is " + label, c + "/upload", "POST", form(["files", "x", name, "text/plain"]), { normalize: uploaded });
await compare("upload a name that is too long", c + "/upload", "POST", form(["files", "x", "n".repeat(300) + ".txt", "text/plain"]), { normalize: statusOnly });
await compare("upload a known name whose part says another type", c + "/upload", "POST", form(["files", "x", "pic.png", "text/plain"]), { normalize: uploaded });
await compare("upload an unknown name whose part says a type", c + "/upload", "POST", form(["files", "x", "README", "image/png"]), { normalize: uploaded });
await compare("upload two files", c + "/upload", "POST", form(["files", "a", "a.txt", "text/plain"], ["files", "b", "b.txt", "text/plain"]), { normalize: uploaded });
await compare("upload a file and a text part", c + "/upload", "POST", form(["files", "a", "a.txt", "text/plain"], ["files", "oops"]), { normalize: uploaded });
await compare("upload only a text part named files", c + "/upload", "POST", form(["files", "oops"]), { normalize: uploaded });
await compare("upload a file under another field", c + "/upload", "POST", form(["file", "x", "a.txt", "text/plain"]), { normalize: uploaded });
await compare("upload as urlencoded with files", c + "/upload", "POST", { raw: "files=abc", type: "application/x-www-form-urlencoded" }, { normalize: uploaded });
await compare("upload as urlencoded without files", c + "/upload", "POST", { raw: "x=abc", type: "application/x-www-form-urlencoded" }, { normalize: uploaded });
await compare("upload a voice recording", c + "/upload", "POST", form(["files", "audio", "voice-1.webm", "audio/webm"]), { normalize: uploaded });
await compare("upload a voice-named file that is no audio", c + "/upload", "POST", form(["files", "audio", "voice-1.txt", "text/plain"]), { normalize: uploaded });
await compare("upload a voice recording in upper case", c + "/upload", "POST", form(["files", "audio", "voice-2.WAV", "audio/wav"]), { normalize: uploaded });
await compare("upload in an unknown project", "/api/project/nope/chat/upload", "POST", form(["files", "x", "a.txt"]), { normalize: uploaded });
await compare("upload needs login", c + "/upload", "POST", form(["files", "x", "a.txt"]), { login: false, normalize: uploaded });
await compare("upload a file of 3 MB", c + "/upload", "POST", form(["files", Buffer.alloc(3_000_000, 1), "big.bin", "application/octet-stream"]), { normalize: uploaded });

const stored = {};
for (const side of ["ts", "rs"]) {
  const r = await call(side, c + "/upload", "POST", form(["files", "one two three", "keep.txt", "text/plain"]));
  stored[side] = basename(r.body.data[0].path);
  check("the upload is in the uploads folder (" + side + ")", existsSync(HOMES[side] + "/uploads/" + stored[side]), r.body);
  check("the file holds what was sent (" + side + ")", readFileSync(HOMES[side] + "/uploads/" + stored[side], "utf8") === "one two three");
}
const served = ({ status, type, body, ...rest }) => ({ status, type, body, ...rest });
const hdr = { headers: ["cache-control", "content-type"], normalize: served };
await compareIds("read the upload", stored, (id) => c + "/uploads/" + id, "GET", undefined, { ...hdr });
await compareIds("read the upload's etag", stored, (id) => c + "/uploads/" + id, "GET", undefined, { headers: ["etag"], normalize: ({ status, etag }) => ({ status, etag: etag?.replace(/"[0-9a-f]{8}-/, '"ID-') }) });
const tag = async (side) => (await call(side, c + "/uploads/" + stored[side])).headers.etag;
const tags = { ts: await tag("ts"), rs: await tag("rs") };
for (const side of ["ts", "rs"]) {
  const r = await call(side, c + "/uploads/" + stored[side], "GET", undefined, { headers: { "If-None-Match": tags[side] } });
  stored[side + "304"] = { status: r.status, etag: r.headers.etag?.replace(/"[0-9a-f]{8}-/, '"ID-'), body: r.body };
}
check("a matching etag answers 304 with the etag", JSON.stringify(stored.ts304) === JSON.stringify(stored.rs304) && stored.ts304.status === 304, [stored.ts304, stored.rs304]);
for (const side of ["ts", "rs"]) {
  const r = await call(side, c + "/uploads/" + stored[side], "GET", undefined, { headers: { "If-None-Match": '"other"' } });
  stored[side + "other"] = r.status;
}
check("another etag answers the file", stored.tsother === 200 && stored.rsother === 200);
await compare("read a missing upload", c + "/uploads/missing.png");
await compare("read a name with dots inside", c + "/uploads/a..b.png");
await compare("read a name with a slash", c + "/uploads/..%2Fsecret");
await compare("read a name with an encoded slash", c + "/uploads/a%2Fb.png");
await compare("read in an unknown project", "/api/project/nope/chat/uploads/x.png");
await compare("read needs login", c + "/uploads/x.png", "GET", undefined, { login: false });
// A name's extension decides the type served.
for (const ext of ["png", "jpg", "jpeg", "gif", "webp", "svg", "txt", "md", "json", "html", "css", "js", "pdf", "zip", "webm", "mp3", "wav", "mp4", "csv", "xml", "bin", "unknownext", "TXT", "tar.gz", "yaml", "yml", "ts", "tsx", "jsx", "mjs", "ico", "bmp", "avif", "ogg", "flac", "m4a", "mov", "avi", "woff", "woff2", "ttf", "wasm", "docx", "xlsx", "rtf", "sh", "py", "rs", "go", "log", "ini", "toml", "tsv", "map", "ics", "vcf", "mpeg", "7z", "gz", "epub", "apk", "heic", "tif", "tiff", "jsonl", "opus", "oga", "Png", "JSON"]) {
  const names = {};
  for (const side of ["ts", "rs"]) {
    names[side] = "typed." + ext;
    mkdirSync(HOMES[side] + "/uploads", { recursive: true });
    writeFileSync(HOMES[side] + "/uploads/" + names[side], "x");
  }
  await compareIds("type of ." + ext, names, (id) => c + "/uploads/" + id, "GET", undefined, { headers: ["content-type", "cache-control"], normalize: ({ status, type, content_type, ...r }) => ({ status, ...r }) });
}
// Older builds wrote to the temporary folder.
for (const side of ["ts", "rs"]) { mkdirSync("/tmp/ppm-uploads", { recursive: true }); }
writeFileSync("/tmp/ppm-uploads/legacy.txt", "old file");
await compare("read from the legacy folder", c + "/uploads/legacy.txt", "GET", undefined, hdr);
for (const side of ["ts", "rs"]) writeFileSync(HOMES[side] + "/uploads/legacy.txt", "new file");
await compare("the durable folder wins over the legacy one", c + "/uploads/legacy.txt", "GET", undefined, hdr);

await compare("discard a missing upload", c + "/uploads/never-there.txt", "DELETE");
await compare("discard a name with a slash", c + "/uploads/a%2Fb", "DELETE");
await compare("discard a name with dots inside", c + "/uploads/a..b", "DELETE");
await compare("discard in an unknown project", "/api/project/nope/chat/uploads/x", "DELETE");
await compare("discard needs login", c + "/uploads/x", "DELETE", undefined, { login: false });
await compareIds("discard an upload", stored, (id) => c + "/uploads/" + id, "DELETE");
check("the discarded file is gone", !existsSync(HOMES.ts + "/uploads/" + stored.ts) && !existsSync(HOMES.rs + "/uploads/" + stored.rs));
await compareIds("read a discarded upload", stored, (id) => c + "/uploads/" + id, "GET");
await compareIds("discard it twice", stored, (id) => c + "/uploads/" + id, "DELETE");
for (const side of ["ts", "rs"]) mkdirSync(HOMES[side] + "/uploads/adir", { recursive: true });
await compare("discard a folder name", c + "/uploads/adir", "DELETE");
check("a folder is not removed", existsSync(HOMES.ts + "/uploads/adir") === existsSync(HOMES.rs + "/uploads/adir"));

// ---- per-turn usage
{
  const usage = (r) => ({ status: r.status, turns: r.body?.data?.turns?.map((t) => ({ ...t, id: typeof t.id, recordedAt: /^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(t.recordedAt) ? "time" : t.recordedAt, usage: { ...t.usage, inputTokens: typeof t.usage.inputTokens, outputTokens: typeof t.usage.outputTokens, cacheReadTokens: typeof t.usage.cacheReadTokens, cacheWriteTokens: typeof t.usage.cacheWriteTokens, costUsd: typeof t.usage.costUsd, cacheHitRate: typeof t.usage.cacheHitRate } })), body: r.body?.turns ? r.body : r.body?.ok === false ? r.body : undefined });
  const three = await make("proj");
  await compareIds("usage before any turn", three, (id) => c + "/sessions/" + id + "/usage", "GET", undefined, { normalize: usage });
  for (const side of ["ts", "rs"]) for (const text of ["first", "second", "third"]) await turn(side, "proj", three[side], text);
  await compareIds("usage after three turns", three, (id) => c + "/sessions/" + id + "/usage", "GET", undefined, { normalize: usage });
  for (const q of ["limit=1", "limit=2", "limit=0", "limit=-1", "limit=abc", "limit=", "limit=1e1", "limit=0x2", "limit=500", "limit=2.5", "limit=%20%202%20", "limit=Infinity", "limit=2&limit=1"]) {
    await compareIds("usage with " + q, three, (id) => c + "/sessions/" + id + "/usage?" + q, "GET", undefined, { normalize: ({ status, body }) => ({ status, n: body?.data?.turns?.length }) });
  }
  const tokens = await Promise.all(["ts", "rs"].map(async (side) => (await call(side, c + "/sessions/" + three[side] + "/usage")).body.data.turns));
  check("newest turn first", tokens.every((t) => t.length === 3 && t[0].id > t[1].id && t[1].id > t[2].id), tokens);
  check("the split adds up the way the reference's does", tokens.every((t) => t.every((x) => x.usage.model && x.usage.contextWindow > 0 && x.usage.inputTokens + x.usage.cacheReadTokens + x.usage.cacheWriteTokens > 0 && x.usage.cacheHitRate >= 0 && x.usage.cacheHitRate <= 1 && x.usage.coldStart === false)), tokens);
  await compare("usage of an id that is no chat", c + "/sessions/not-a-chat/usage");
  await compare("usage in an unknown project", "/api/project/nope/chat/sessions/x/usage");
  await compareIds("usage needs login", three, (id) => c + "/sessions/" + id + "/usage", "GET", undefined, { login: false });
}

finish("basic-chat");
