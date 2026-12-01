// Paired file review requests with scratch session records, a Git repository and disposable files.
import { Database } from "bun:sqlite";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, readdirSync, writeFileSync, existsSync, utimesSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { compare, compareIds, compareSides, call, check, finish, maskPaths, HOMES } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/basic-fc/ts/p", rs: "/scratch/basic-fc/rs/p" };
const others = { ts: "/scratch/basic-fc/ts/q", rs: "/scratch/basic-fc/rs/q" };
for (const p of [...Object.values(roots), ...Object.values(others)]) mkdirSync(p, { recursive: true });
for (const side of ["ts", "rs"]) writeFileSync(roots[side] + "/a.txt", "one\ntwo\n");
maskPaths("/scratch/basic-fc/ts/", "/scratch/basic-fc/rs/");
const raw = (text) => ({ raw: text, type: "application/json" });
const P = "/api/project/p/chat/sessions/";
const sha = (path) => createHash("sha256").update(path).digest("hex");

await compareSides("add project p", "/api/projects", "POST", { ts: { path: roots.ts, name: "p" }, rs: { path: roots.rs, name: "p" } }, { normalize: ({ status }) => ({ status }) });
await compareSides("add project q", "/api/projects", "POST", { ts: { path: others.ts, name: "q" }, rs: { path: others.rs, name: "q" } }, { normalize: ({ status }) => ({ status }) });

// ---- a session PPM has no record of and keeps nothing for: every check, then "no change" everywhere
const S = P + "s1/file-changes";
const matrix = [
  ["POST", P + "bad%20id/file-changes", {}],
  ["POST", P + "..%2Fx/file-changes", {}],
  ["POST", "/api/project/nope/chat/sessions/s1/file-changes", {}],
  ["GET", "/api/project/nope/chat/sessions/s1/file-changes/turns"],
  ["POST", S, {}],
  ["POST", S, { paths: ["a.txt", 5, "/etc/hostname", "nope.txt", "../x", "", "sub/../a.txt"] }],
  ["POST", S, { paths: "a.txt" }],
  ["POST", S, raw("{nope")],
  ["POST", S, raw("5")],
  ["POST", S, raw("null")],
  ["GET", S + "/diff"],
  ["GET", S + "/diff?path="],
  ["GET", S + "/diff?path=a.txt"],
  ["GET", S + "/diff?path=/etc/hostname&path=a.txt"],
  ["POST", S + "/reviewed", {}],
  ["POST", S + "/reviewed", { files: [] }],
  ["POST", S + "/reviewed", { files: [], reviewed: "yes" }],
  ["POST", S + "/reviewed", { files: [], reviewed: true }],
  ["POST", S + "/reviewed", { files: [{ path: "a.txt", version: "x" }, { path: "", version: "y" }, { path: "b.txt" }, 5, null], reviewed: true }],
  ["POST", S + "/reviewed", { files: [{ path: "a.txt", version: "x" }, { path: "./a.txt", version: "x" }], reviewed: false }],
  ["POST", S + "/reviewed", raw("null")],
  ["POST", S + "/answer", {}],
  ["POST", S + "/answer", { answer: "keep", files: [] }],
  ["POST", S + "/answer", { answer: "keep" }],
  ["POST", S + "/answer", { answer: "bogus", files: [{ path: "a.txt", version: "x" }] }],
  ["POST", S + "/answer", { answer: "keep", files: [{ path: "a.txt" }] }],
  ["POST", S + "/answer", { answer: "keep", files: [{ path: "", version: "x" }] }],
  ["POST", S + "/answer", { answer: "keep", files: [{ path: "a.txt", version: "x", keys: "k" }] }],
  ["POST", S + "/answer", { answer: "keep", files: [{ path: "a.txt", version: "x", keys: [] }] }],
  ["POST", S + "/answer", { answer: "keep", files: [{ path: "a.txt", version: "x", keys: [5, ""] }] }],
  ["POST", S + "/answer", { answer: "keep", files: [{ path: "a.txt", version: "x" }] }],
  ["POST", S + "/answer", { answer: "open", files: [{ path: "a.txt", version: "x", keys: ["k"] }, { path: "./a.txt", version: "y" }, { path: "/etc/hostname", version: "z" }] }],
  ["POST", S + "/answer", { answer: "revert", files: [{ path: "a.txt", version: "x", keys: ["k"] }] }],
  ["POST", S + "/answer", raw("[]")],
  ["POST", S + "/answer", raw("null")],
  ["POST", S + "/undo", {}],
  ["POST", S + "/undo", { undoId: "" }],
  ["POST", S + "/undo", { undoId: 5 }],
  ["POST", S + "/undo", { undoId: "nope" }],
  ["POST", S + "/undo", { undoId: "00000000-0000-4000-8000-000000000001" }],
  ["POST", S + "/undo", raw("null")],
  ["POST", S + "/revert-turn", {}],
  ["POST", S + "/revert-turn", { calls: [] }],
  ["POST", S + "/revert-turn", { calls: ["", 5] }],
  ["POST", S + "/revert-turn", { calls: ["toolu_x"] }],
  ["POST", S + "/revert-turn", { calls: ["toolu_x"], apply: [] }],
  ["POST", S + "/revert-turn", { calls: ["toolu_x"], apply: [{ path: "a.txt" }] }],
  ["POST", S + "/revert-turn", { calls: ["toolu_x"], apply: "a.txt" }],
  ["POST", S + "/revert-turn", { calls: ["toolu_x"], apply: [{ path: "a.txt", version: "x" }] }],
  ["POST", S + "/revert-turn", raw("null")],
  ["GET", S + "/turns"],
  ["GET", S + "/turns?limit=3&providerId=codex"],
  ["GET", S + "/turns?limit=0"],
  ["GET", S + "/turns?providerId=nope"],
  ["GET", S + "/count"],
];
for (const [method, path, body] of matrix) await compare(JSON.stringify(body ?? "").slice(0, 70), path, method, body);
for (const method of ["GET", "POST"]) await compare("needs login", S + (method === "GET" ? "/turns" : ""), method, method === "POST" ? {} : undefined, { login: false });

// ---- sessions PPM created: the same answers, ids masked
const make = async (project, title) => {
  const ids = {};
  for (const side of ["ts", "rs"]) ids[side] = (await call(side, "/api/project/" + project + "/chat/sessions", "POST", { providerId: "claude", title })).body.data.id;
  return ids;
};
const one = await make("p", "One");
const at = (ids, tail) => ({ ts: P + ids.ts + "/file-changes" + tail, rs: P + ids.rs + "/file-changes" + tail });
const ask = (label, ids, tail, method, body, opts) => compareIds(label, ids, (id) => P + id + "/file-changes" + tail, method, body, opts);
await ask("created: list", one, "", "POST", {});
await ask("created: list with paths", one, "", "POST", { paths: ["a.txt", "/etc/hostname", "missing.txt"] });
await ask("created: diff of an unchanged file", one, "/diff?path=a.txt", "GET");
await ask("created: reviewed true", one, "/reviewed", "POST", { files: [{ path: "a.txt", version: "x" }], reviewed: true });
await ask("created: answer", one, "/answer", "POST", { answer: "keep", files: [{ path: "a.txt", version: "x" }] });
await ask("created: revert-turn", one, "/revert-turn", "POST", { calls: ["toolu_a"] });
await ask("created: turns", one, "/turns", "GET");
await ask("created: count", one, "/count", "GET");

// another project's session, and the project's own session asked through another project
const theirs = await make("q", "Theirs");
await ask("a session of another project is not found", theirs, "", "POST", {});
await ask("a session of another project: turns", theirs, "/turns", "GET");
await ask("a session of another project: diff", theirs, "/diff?path=a.txt", "GET");
await ask("a session of another project: undo", theirs, "/undo", "POST", { undoId: "x" });

// a session PPM has no record of that has kept writes: not found (the project's own check cannot vouch for it)
const home = (side) => HOMES[side] + "/session-baselines";
for (const side of ["ts", "rs"]) {
  mkdirSync(home(side) + "/ghost", { recursive: true });
  writeFileSync(home(side) + "/ghost/" + sha(roots[side] + "/a.txt") + ".json", JSON.stringify({ path: roots[side] + "/a.txt", existed: true, content: "x", capturedAt: new Date().toISOString() }));
}
for (const [method, tail, body] of [["POST", "", {}], ["GET", "/turns"], ["GET", "/diff?path=a.txt"], ["POST", "/reviewed", { files: [], reviewed: true }]]) {
  await compare("unrecorded session with kept writes " + tail, P + "ghost/file-changes" + tail, method, body);
}
// ... and one that kept only review marks is still passed
for (const side of ["ts", "rs"]) mkdirSync(home(side) + "/marksonly/reviewed", { recursive: true });
await compare("unrecorded session with only marks", P + "marksonly/file-changes", "POST", {});

// ---- unmarking: a mark in force is cleared once; a parent's mark is seen through a fork
const mark = (side, id, path, extra = {}) => {
  mkdirSync(home(side) + "/" + id + "/reviewed", { recursive: true });
  writeFileSync(home(side) + "/" + id + "/reviewed/" + sha(path) + ".json", JSON.stringify({ path, existed: true, content: "one\n", hash: "h", version: "1:1", markedAt: "2026-11-01T00:00:00.000Z", ...extra }));
};
const readMark = (side, id, path) => {
  const file = home(side) + "/" + id + "/reviewed/" + sha(path) + ".json";
  if (!existsSync(file)) return null;
  const { markedAt, ...rest } = JSON.parse(readFileSync(file, "utf8"));
  return { ...rest, markedAt: typeof markedAt };
};
for (const side of ["ts", "rs"]) mark(side, one[side], roots[side] + "/a.txt");
await ask("unmark a marked file", one, "/reviewed", "POST", { files: [{ path: "a.txt", version: "v" }], reviewed: false });
{
  const [a, b] = ["ts", "rs"].map((side) => readMark(side, one[side], roots[side] + "/a.txt"));
  const sorted = (v) => JSON.stringify(v, Object.keys(v ?? {}).sort());
  check("the cleared record is written", sorted(a).replaceAll(roots.ts, "@P") === sorted(b).replaceAll(roots.rs, "@P") && a?.cleared === true, { ts: a, rs: b });
}
await ask("unmark it again", one, "/reviewed", "POST", { files: [{ path: "a.txt", version: "v" }], reviewed: false });
await ask("unmark an unmarked file", one, "/reviewed", "POST", { files: [{ path: "nothing.txt", version: "v" }], reviewed: false });

const parent = await make("p", "Parent");
for (const side of ["ts", "rs"]) mark(side, parent[side], roots[side] + "/a.txt");
const child = await make("p", "Child");
for (const side of ["ts", "rs"]) {
  const db = new Database(HOMES[side] + "/" + (side === "ts" ? "ppm.db" : "ppm-rs.db"));
  db.exec("PRAGMA busy_timeout=5000");
  if (side === "ts") db.query("INSERT INTO session_branches(child_id,parent_id,fork_msg_id,root_id) VALUES (?,?,?,?)").run(child[side], parent[side], "m", parent[side]);
  else db.query("INSERT INTO chat_branches(child,parent) VALUES (?,?)").run(child[side], parent[side]);
  db.close();
}
await ask("unmark through a fork", child, "/reviewed", "POST", { files: [{ path: "a.txt", version: "v" }], reviewed: false });
{
  const [a, b] = ["ts", "rs"].map((side) => ({ own: readMark(side, child[side], roots[side] + "/a.txt"), parent: readMark(side, parent[side], roots[side] + "/a.txt")?.cleared ?? false }));
  const tree = (side) => readdirSync(home(side), { recursive: true }).filter((n) => n.includes(child[side]) || n.includes(parent[side])).map((n) => n.split(child[side]).join("CHILD").split(parent[side]).join("PARENT"));
  const canon = (v) => JSON.stringify(v, (_, x) => (x && typeof x === "object" && !Array.isArray(x) ? Object.fromEntries(Object.keys(x).sort().map((k) => [k, x[k]])) : x));
  check("the fork holds the cleared record, the parent's mark stays", canon(a).replaceAll(roots.ts, "@P") === canon(b).replaceAll(roots.rs, "@P") && a.own?.cleared === true && a.parent === false, { ts: a, rs: b, trees: [tree("ts"), tree("rs")], ids: [child, parent] });
}
await ask("unmark through a fork again", child, "/reviewed", "POST", { files: [{ path: "a.txt", version: "v" }], reviewed: false });
await ask("a fork's count", child, "/count", "GET");

const gapIds = await make("p", "Gap");
for (const side of ["ts", "rs"]) {
  const dir = home(side) + "/" + gapIds[side];
  const path = roots[side] + "/a.txt";
  mkdirSync(dir, {recursive:true});
  writeFileSync(dir + "/" + sha(path) + ".json", JSON.stringify({path, existed:true, content:"zero\n", capturedAt:"2026-01-01T00:00:00Z"}));
  utimesSync(path, 1700000000, 1700000000);
}
await ask("list compares with the captured file", gapIds, "", "POST", {});
await ask("diff includes the captured and current text", gapIds, "/diff?path=a.txt", "GET");
await ask("stale answer returns the current comparison",gapIds,"/answer","POST",{ answer:"keep",files:[{path:"a.txt",version:"x"}] });
for (const side of ["ts","rs"]) {
  const url = P + gapIds[side] + "/file-changes";
  const answer = await call(side,url + "/answer","POST",{answer:"keep",files:[{path:"a.txt",version:"8:1700000000000"}]});
  const kept = answer.body.data;
  check(side + " keep journals the marked file",answer.status === 200 && kept.files[0].file.reviewed && kept.files[0].file.blocks.every(b=>b.kept) && typeof kept.undoId === "string",answer);
  const undo = await call(side,url + "/undo","POST",{undoId:kept.undoId});
  check(side + " undo restores open blocks",undo.status === 200 && !undo.body.data.stale && !undo.body.data.files[0].file.reviewed && undo.body.data.files[0].file.blocks.every(b=>!b.kept),undo);
  const again = await call(side,url + "/undo","POST",{undoId:kept.undoId});
  check(side + " journal consumed once",again.status === 200 && again.body.data.stale === true,again);
  const reverted = await call(side,url + "/answer","POST",{answer:"revert",files:[{path:"a.txt",version:"8:1700000000000"}]});
  check(side + " revert writes the captured bytes",reverted.status===200 && typeof reverted.body.data.undoId==="string" &&
    reverted.body.data.files[0].file===null && readFileSync(roots[side]+"/a.txt","utf8")==="zero\n",reverted);
  const restored = await call(side,url + "/undo","POST",{undoId:reverted.body.data.undoId});
  check(side + " undo restores bytes from the revert journal",restored.status===200 && !restored.body.data.stale &&
    readFileSync(roots[side]+"/a.txt","utf8")==="one\ntwo\n",restored);
  utimesSync(roots[side]+"/a.txt",1700000000,1700000000);
}
await ask("review rejects a stale version",gapIds,"/reviewed","POST",{files:[{path:"a.txt",version:"x"}],reviewed:true});
await ask("review marks the shown version",gapIds,"/reviewed","POST",{files:[{path:"a.txt",version:"8:1700000000000"}],reviewed:true});
await ask("reviewed blocks are kept",gapIds,"/diff?path=a.txt","GET");
for (const root of Object.values(roots)) {
  writeFileSync(root + "/a.txt","three\n");
  utimesSync(root + "/a.txt",1700000001,1700000001);
}
await ask("subsequent edit compares against the review mark",gapIds,"/diff?path=a.txt","GET");
for (const side of ["ts","rs"]) {
  const dir = home(side) + "/" + gapIds[side] + "/undo";
  mkdirSync(dir,{recursive:true});
  writeFileSync(dir + "/00000000-0000-4000-8000-0000000000aa.json","{}");
}
await ask("malformed undo journal",gapIds,"/undo","POST",{undoId:"00000000-0000-4000-8000-0000000000aa"});
{
  for (const root of Object.values(roots)) {
    const git = (...args) => execFileSync("/usr/bin/git", ["-C",root,...args], {stdio:"pipe"});
    git("init","--quiet");
    writeFileSync(root + "/tracked.txt","before\r\n");
    git("add","tracked.txt");
    git("-c","user.name=Fixture","-c","user.email=fixture@example.invalid","commit","--quiet","-m","fixture");
    writeFileSync(root + "/tracked.txt","after\r\n");
    utimesSync(root + "/tracked.txt",1700000000,1700000000);
  }
  await ask("diff compares a tracked file against HEAD", gapIds, "/diff?path=tracked.txt","GET");
  for (const side of ["ts","rs"]) {
    const r = await call(side,P + gapIds[side] + "/file-changes/diff?path=tracked.txt");
    check(side + " returns both Git versions", r.status === 200 && r.body.data.original === "before\r\n" && r.body.data.modified === "after\r\n",r);
  }
}
const turnIds = await make("p","Recorded turn");
for (const side of ["ts","rs"]) {
  const path=roots[side]+"/turn.txt";
  const folder=home(side)+"/"+turnIds[side]+"/history";
  mkdirSync(folder,{recursive:true});
  const before="left\nold\nright\n", after="left\nnew\nright\n";
  const log=[{path},{c:"edit",p:"b",t:1,h:sha(before),f:before},
    {c:"edit",p:"a",t:2,h:sha(after),d:[1,-1,"new\n",1]}];
  writeFileSync(folder+"/"+sha(path)+".jsonl",log.map(x=>JSON.stringify(x)).join("\n")+"\n");
  writeFileSync(path,after+"extra\n");
  utimesSync(path,1700000000,1700000000);
}
await ask("preview recorded turn with unrelated later edit",turnIds,"/revert-turn","POST",{calls:["edit"]});
await ask("stale apply writes nothing",turnIds,"/revert-turn","POST",{calls:["edit"],apply:[]});
for (const side of ["ts","rs"]) {
  const path=roots[side]+"/turn.txt";
  const url=P+turnIds[side]+"/file-changes";
  const post=(route,body)=>call(side,url+route,"POST",body);
  const preview=(await post("/revert-turn",{calls:["edit"]})).body.data.files;
  check(side+" preview identifies the selected write",preview.length===1 && preview[0].action==="edit" && preview[0].changes===1 && preview[0].added===1 && preview[0].removed===1,preview);
  const applied=await post("/revert-turn",{calls:["edit"],apply:preview});
  check(side+" turn revert preserves later edit",typeof applied.body.data?.undoId==="string" && readFileSync(path,"utf8")==="left\nold\nright\nextra\n",applied);
  const undo=await post("/undo",{undoId:applied.body.data.undoId});
  check(side+" undo restores pre-revert bytes",undo.status===200 && !undo.body.data.stale && readFileSync(path,"utf8")==="left\nnew\nright\nextra\n",undo);
  const log=home(side)+"/"+turnIds[side]+"/history/"+sha(path)+".jsonl";
  const next="left\nlater edit\nright\n";
  const prior="left\nnew\nright\n";
  writeFileSync(log,[{c:"later",p:"b",t:3,h:sha(prior)},{c:"later",p:"a",t:4,h:sha(next),f:next}].map(x=>JSON.stringify(x)).join("\n")+"\n",{flag:"a"});
  writeFileSync(path,next);
  utimesSync(path,1700000001,1700000001);
}
await ask("later tool gets credit for the overlapping line",turnIds,"/revert-turn","POST",{calls:["edit"]});
finish("basic-file-changes");
