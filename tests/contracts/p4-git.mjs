import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";

for (const [port, home, file, sql] of [
  [8293, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8291, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db = new Database(home + "/" + file, { readonly: true });
  const { token } = db.query(sql).get();
  db.close();
  const root = mkdtempSync("/tmp/git-contract-");
  const repo = root + "/nested";
  mkdirSync(repo);
  const git = (...args) => execFileSync("git", ["-C", repo, ...args], { encoding: "utf8" });
  git("init", "-q", "-b", "main");
  git("config", "user.name", "Fixture");
  git("config", "user.email", "fixture@example.invalid");
  writeFileSync(repo + "/tracked", "one\n");
  git("add", "tracked");
  git("commit", "-qm", "base");
  const request = async (path, body) => {
    const res = await fetch("http://127.0.0.1:" + port + path, {
      method: body ? "POST" : "GET",
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: body && JSON.stringify(body),
    });
    return [res.status, await res.json()];
  };
  assert.equal((await request("/api/projects", {name:"review",path:root}))[0], 201);
  const base = "/api/project/review/git/";
  const action = (name, body) => request(base + name + "?repo=" + encodeURIComponent(repo), body);
  writeFileSync(repo + "/tracked", "two\n");
  assert.deepEqual(await action("diff"), [200, {ok:true,data:{diff:git("diff")}}]);
  assert.deepEqual(await action("diff-stat"), [200,{ok:true,data:[{path:"tracked",additions:1,deletions:1}]}]);
  assert.deepEqual(await action("stage",{files:["tracked"]}), [200,{ok:true,data:{staged:["tracked"]}}]);
  assert.equal(git("show",":tracked"), "two\n");
  assert.deepEqual(await action("unstage",{files:["tracked"]}), [200,{ok:true,data:{unstaged:["tracked"]}}]);
  assert.equal(git("show",":tracked"), "one\n");
  git("mv", "tracked", "renamed");
  writeFileSync(repo + "/.gitignore","ignored\n");
  writeFileSync(repo + "/ignored","ignore me");
  const status=(await action("status"))[1].data;
  assert.deepEqual(status,{current:"main",ahead:0,behind:0,tracking:null,staged:[{path:"renamed",oldPath:"tracked",status:"R"}],unstaged:[{path:"renamed",status:"M"}],untracked:[".gitignore"]});
  const origin=root+"/origin.git";
  execFileSync("git",["init","--quiet","--bare",origin]);
  git("remote","add","origin",origin);
  assert.deepEqual(await action("publish",{}),[200,{ok:true,data:{remote:"origin",branch:"main"}}]);
  assert.deepEqual(await action("fetch",{prune:true}),[200,{ok:true,data:{fetched:true}}]);
  assert.deepEqual(await action("push",{remote:"origin",branch:"main"}),[200,{ok:true,data:{pushed:true}}]);
  assert.deepEqual(await action("pull",{}),[200,{ok:true,data:{pulled:true}}]);
  assert.equal(execFileSync("git",["--git-dir",origin,"rev-parse","main"],{encoding:"utf8"}),git("rev-parse","HEAD"));
  console.log("PASS port",port,"publish, fetch, push and pull against private bare fixture");
  git("worktree","add","--quiet","--detach",root + "/linked");
  const trees=(await action("worktrees"))[1].data;
  assert.equal(trees.length,2);
  assert.equal(trees[0].isMain,true);
  assert.equal(trees[1].path,root + "/linked");
  assert.equal(trees[1].isDetached,true);
  console.log("PASS port",port,"ignored and renamed status plus detached worktree");
  console.log("PASS port", port, "nested repo diff, diff-stat, stage and unstage with index readback");
}
