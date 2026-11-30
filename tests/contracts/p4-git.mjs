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
  const request = async (path, body, method) => {
    const res = await fetch("http://127.0.0.1:" + port + path, {
      method: method ?? (body ? "POST" : "GET"),
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: body && JSON.stringify(body),
    });
    return [res.status, await res.json()];
  };
  assert.equal((await request("/api/projects", {name:"review",path:root}))[0], 201);
  const base = "/api/project/review/git/";
  const action = (name, body) => request(base + name + "?repo=" + encodeURIComponent(repo), body);
  writeFileSync(repo + "/tracked", "two\n");
  const full=await request(base+"file-full-diff?file=tracked&repo="+encodeURIComponent(repo));
  assert.deepEqual(full,[200,{ok:true,data:{original:"one\n",modified:"two\n",binary:false,originalSize:4,modifiedSize:4}}]);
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
  assert.deepEqual(await action("branch/create",{name:"feature"}),[200,{ok:true,data:{created:"feature"}}]);
  assert.equal(git("branch","--show-current").trim(),"feature");
  assert.deepEqual(await action("checkout",{ref:"main"}),[200,{ok:true,data:{checkedOut:"main"}}]);
  assert.deepEqual(await action("merge",{source:"feature"}),[200,{ok:true,data:{merged:"feature"}}]);
  assert.deepEqual(await action("branch/delete",{name:"feature"}),[200,{ok:true,data:{deleted:"feature"}}]);
  assert.deepEqual(await action("tag",{name:"v1"}),[200,{ok:true,data:{tagged:"v1"}}]);
  assert.equal(git("rev-parse","v1"),git("rev-parse","HEAD"));
  console.log("PASS port",port,"branch creation, checkout, merge, delete and tagging");
  const branches=(await action("branches"))[1].data;
  assert.equal(branches.length,1);assert.equal(branches[0].name,"main");assert.equal(branches[0].current,true);
  assert.equal(branches[0].commitHash,git("rev-parse","--short","HEAD").trim());
  git("tag","-a","annotated","-m","tag annotation");
  const refs=(await action("refs"))[1].data;
  const tag=refs.find(r=>r.name==="annotated");
  assert.equal(tag.subject,"base");assert.equal(tag.author,"Fixture");assert.equal(tag.hash,git("rev-parse","HEAD").trim());
  console.log("PASS port",port,"branch picker and annotated tag resolve to the underlying commit");
  const before=git("status","--porcelain");
  const saved=(await action("stash",{message:"checkpoint",includeUntracked:true}))[1].data;
  assert(saved.stashed);
  assert.equal(saved.stash.message,"checkpoint");
  assert.equal(saved.stash.branch,"main");
  assert.deepEqual((await action("stashes"))[1].data,[saved.stash]);
  assert.equal(git("status","--porcelain"),"?? ignored\n");
  const restored=await action("stash/pop",{index:0,hash:saved.stash.hash});
  assert.deepEqual(restored,[200,{ok:true,data:{pop:true,indexRestored:true}}]);
  assert.equal(git("status","--porcelain"),before);
  console.log("PASS port",port,"stash pop restores the staged rename and the unstaged edit");
  const draftPath=base+"commit-draft?repo="+encodeURIComponent(repo);
  assert.deepEqual((await request(draftPath))[1].data,{message:"",updatedAt:null});
  const draft=(await request(draftPath,{message:"rename tracked file",clientId:"fixture"},"PUT"))[1].data;
  assert.equal(draft.message,"rename tracked file");assert(draft.updatedAt);
  const committed=(await action("commit",{message:draft.message}))[1].data;
  assert.equal(committed.hash,git("rev-parse","HEAD").trim());
  assert.deepEqual((await request(draftPath))[1].data,{message:"",updatedAt:null});
  console.log("PASS port",port,"persisted commit draft clears after a successful commit");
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
  const reviewPath=root + "/review-worktree";
  assert.deepEqual(await action("worktree/add",{path:reviewPath,newBranch:"review-tree"}),[200,{ok:true,data:{added:reviewPath}}]);
  assert.deepEqual(await action("worktree/remove",{path:reviewPath}),[200,{ok:true,data:{removed:reviewPath}}]);
  assert.equal((await action("worktree/remove",{path:repo}))[0],400);
  assert.deepEqual(await action("worktree/prune",{}),[200,{ok:true,data:{pruned:true}}]);
  console.log("PASS port",port,"add, remove and prune linked worktrees; preserve the main worktree");
  writeFileSync(repo+"/fixture.bin",Buffer.alloc(5*1024*1024+1));
  git("add","fixture.bin");git("commit","-qm","large blob");
  const large=await fetch("http://127.0.0.1:"+port+base+"file-blob?file=fixture.bin&repo="+encodeURIComponent(repo),{headers:{Authorization:"Bearer "+token}});
  assert.equal(large.status,port===8293?200:413);
  if(port===8293)assert.equal((await large.arrayBuffer()).byteLength,5*1024*1024+1);
  else assert.deepEqual(await large.json(),{ok:false,error:"File too large (>5MB)"});
  assert.equal((await request(base+"file-full-diff?file=fixture.bin&repo="+encodeURIComponent(repo)))[0],port===8293?200:413);
  console.log("PASS port",port,"full working-tree diff and documented Git blob size limit");
  console.log("PASS port",port,"ignored and renamed status plus detached worktree");
  console.log("PASS port", port, "nested repo diff, diff-stat, stage and unstage with index readback");
}
