import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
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
  const blame=(await request(base+"blame?rev=HEAD&path=tracked&repo="+encodeURIComponent(repo)))[1].data;
  const baseHash=git("rev-parse","HEAD").trim();
  assert.deepEqual(blame.lines,[{hash:baseHash,finalLine:1,origLine:1}]);
  assert.equal(blame.commits[baseHash].author,"Fixture");
  const hover=(await request(base+"commit-line?path=tracked&line=1&hash="+baseHash+"&repo="+encodeURIComponent(repo)))[1].data;
  assert.deepEqual(hover.added,["one"]);assert.deepEqual(hover.removed,[]);assert.equal(hover.message,"base");
  console.log("PASS port",port,"blame lines and hover resolve commit, author and source text");
  {
    writeFileSync(repo+"/untracked-note","fresh\n");
    const d=(await request(base+"file-diff?file=untracked-note&repo="+encodeURIComponent(repo)))[1].data;
    assert(d.diff.includes("+fresh\n"));console.log("PASS port",port,"untracked single-file diff");
    (await import("node:fs")).unlinkSync(repo+"/untracked-note");
  }
  const indexPath=base+"index-base?path=tracked&repo="+encodeURIComponent(repo);
  const indexed=(await request(indexPath))[1].data;
  assert.deepEqual(indexed,{state:"ok",oid:git("rev-parse",":tracked").trim(),content:"one\n"});
  assert.deepEqual((await request(indexPath+"&known="+indexed.oid))[1].data,{state:"same",oid:indexed.oid});
  console.log("PASS port",port,"editor index baseline and unchanged object ID");
  const full=await request(base+"file-full-diff?file=tracked&repo="+encodeURIComponent(repo));
  assert.deepEqual(full,[200,{ok:true,data:{original:"one\n",modified:"two\n",binary:false,originalSize:4,modifiedSize:4}}]);
  assert.deepEqual(await action("diff"), [200, {ok:true,data:{diff:git("diff")}}]);
  assert.deepEqual(await action("diff-stat"), [200,{ok:true,data:[{path:"tracked",additions:1,deletions:1}]}]);
  assert.deepEqual(await action("stage",{files:["tracked"]}), [200,{ok:true,data:{staged:["tracked"]}}]);
  assert.equal(git("show",":tracked"), "two\n");
  assert.deepEqual(await action("unstage",{files:["tracked"]}), [200,{ok:true,data:{unstaged:["tracked"]}}]);
  assert.equal(git("show",":tracked"), "one\n");
  const hunkUrl=base+"hunks?path=tracked&repo="+encodeURIComponent(repo);
  const hunk=(await request(hunkUrl))[1].data.hunks[0];
  assert.equal(hunk.id, new Bun.CryptoHasher("sha256").update("1 1 \n-one\n+two").digest("hex").slice(0,32));
  assert.equal((await action("stage-hunks",{path:"tracked",hunks:[{hunk:0,id:hunk.id}]}))[0],200);
  assert.equal(git("show",":tracked"),"two\n");
  assert.equal((await action("unstage-hunks",{path:"tracked",hunks:[{hunk:0,id:hunk.id}]}))[0],200);
  assert.equal(git("show",":tracked"),"one\n");
  console.log("PASS port",port,"fingerprinted hunk stage and unstage preserve index bytes");
  for (const [route, payload] of [
    ["discard-hunks", {path:"tracked", hunks:[{hunk:0,id:hunk.id}]}],
    ["discard", {files:["tracked"]}],
  ]) {
    const [status, result] = await action(route,payload);
    assert.equal(status,200,JSON.stringify(result));
    const id = result.data.undo.id;
    assert.equal(readFileSync(repo+"/tracked","utf8"),"one\n");
    assert((await action("discards"))[1].data.some(item => item.id === id));
    writeFileSync(repo+"/tracked","later edit\n");
    assert.equal((await action("discard/undo",{id}))[0],409);
    assert.equal(readFileSync(repo+"/tracked","utf8"),"later edit\n");
    writeFileSync(repo+"/tracked","one\n");
    assert.equal((await action("discard/undo",{id}))[0],200);
    assert.equal(readFileSync(repo+"/tracked","utf8"),"two\n");
    console.log("PASS port",port,route,"undo restores bytes and refuses a later edit");
  }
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
  const graph=(await action("graph"))[1].data;
  assert.equal(graph.head,baseHash);
  assert.equal(graph.commits[0].hash,baseHash);assert.equal(graph.commits[0].authorName,"Fixture");
  assert.deepEqual(graph.commits[0].parents,[]);
  assert.equal(graph.branches[0].commitHash,baseHash);
  assert.deepEqual(await request(base+"pr-url?branch=main&repo="+encodeURIComponent(repo)),[200,{ok:true,data:{url:null}}]);
  console.log("PASS port",port,"Git history and pull request link without an origin");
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
  const undone=await action("commit/undo",{hash:committed.hash});
  assert.equal(undone[0],200);assert.equal(undone[1].data.draft.message,draft.message);
  assert.equal(git("rev-parse","HEAD").trim(),baseHash);
  committed.hash=(await action("commit",{message:draft.message}))[1].data.hash;
  assert.equal((await action("operation/abort",{}))[0],409);
  console.log("PASS port",port,"undo keeps the staged change and restores the draft");
  const review=(await request(base+"branch-diff?base=v1&head=main&repo="+encodeURIComponent(repo)))[1].data;
  assert.equal(review.mergeBase,baseHash);assert.equal(review.headCommit,committed.hash);
  assert.equal(review.files[0].oldPath,"tracked");assert.equal(review.files[0].path,"renamed");
  assert.equal(review.files[0].status,"R");assert.equal(review.omitted,0);
  console.log("PASS port",port,"branch review pins head and merge base and identifies the rename");
  const origin=root+"/origin.git";
  execFileSync("git",["init","--quiet","--bare",origin]);
  git("remote","add","origin",origin);
  assert.deepEqual(await action("publish",{}),[200,{ok:true,data:{remote:"origin",branch:"main"}}]);
  assert.deepEqual(await action("fetch",{prune:true}),[200,{ok:true,data:{fetched:true}}]);
  assert.deepEqual(await action("push",{remote:"origin",branch:"main"}),[200,{ok:true,data:{pushed:true}}]);
  assert.deepEqual(await action("pull",{}),[200,{ok:true,data:{pulled:true}}]);
  assert.equal(execFileSync("git",["--git-dir",origin,"rev-parse","main"],{encoding:"utf8"}),git("rev-parse","HEAD"));
  console.log("PASS port",port,"publish, fetch, push and pull against private bare fixture");
  const cloned=await request("/api/projects/git/clone",{url:origin,targetDir:root,name:"from-bare"});
  assert.equal(cloned[0],201);assert.deepEqual(cloned[1].data,{path:root+"/from-bare",project:{path:root+"/from-bare",name:"from-bare"}});
  console.log("PASS port",port,"clone local bare repository and register as a project");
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
  const published=git("rev-parse","HEAD").trim();
  git("push","--quiet","origin","HEAD:refs/heads/review-copy");
  const reviewHead=(await action("changes"))[1].data;
  assert.equal(reviewHead.branch.ahead,1);
  assert.equal(reviewHead.lastCommit.pushed,false);
  assert.equal((await action("commit/undo",{hash:published}))[0],200);
  assert.notEqual(git("rev-parse","HEAD").trim(),published);
  assert.equal(git("rev-parse","origin/review-copy").trim(),published);
  console.log("PASS port",port,"Undo of a tip ahead of its upstream preserves the published review copy");
}
