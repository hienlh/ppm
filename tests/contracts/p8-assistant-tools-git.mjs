// Paired contract for the Assistant's git tools (git_status, git_log, git_diff, git_branches, git_stage, git_discard, git_undo,
// git_commit, git_sync, git_branch, git_stash, git_history) against the pinned TypeScript, on scratch repositories only.
// Regression assertions, each also compared step by step with the reference:
//  - path confinement: `repo` is only ever a repository PPM's own discovery lists for the project (never `../x`, an absolute
//    path, or a repository of another project); `files` are only paths git_status lists; nothing outside is touched;
//  - private data: no author e-mail and no remote URL (with its token) ever reaches an answer;
//  - matching approvals: every write asks first with a card naming the exact state; a Deny or a stopped turn changes nothing; a
//    change made while the card waited stops the call (`stale`) before anything runs;
//  - hard limits: a push asks even in Full mode, where the other writes do not.
// (Unattended turns — a watch's wake turn is refused any card — are covered at the broker, in the Rust unit tests.)
import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {chmodSync,mkdirSync,rmSync,writeFileSync} from "node:fs";
import {assertNoCard,runPaired} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const ROOT=H+"/proj-git";
const scrub=(text,label)=>text
  .replaceAll(ROOT+"/"+label,"<GIT>")
  .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g,"UUID")
  .replace(/\b[0-9a-f]{40}\b/g,"HASH40")
  .replace(/\b(?=[0-9a-f]*\d)(?=[0-9a-f]*[a-f])[0-9a-f]{7,12}\b/g,"HASH7")
  .replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?([+-]\d\d:\d\d|Z)/g,"ISO");

await runPaired("Assistant git tools",async kit=>{
  const {call,rec,mode,turn,tool,refusals}=kit;
  const P=ROOT+"/"+kit.label;
  const env={...process.env,GIT_AUTHOR_NAME:"Dev",GIT_AUTHOR_EMAIL:"dev@example.invalid",GIT_COMMITTER_NAME:"Dev",GIT_COMMITTER_EMAIL:"dev@example.invalid",GIT_CONFIG_GLOBAL:"/dev/null",GIT_CONFIG_SYSTEM:"/dev/null"};
  const git=(dir,...args)=>execFileSync("git",args,{cwd:dir,env,encoding:"utf8"});
  const write=(path,text)=>{mkdirSync(path.slice(0,path.lastIndexOf("/")),{recursive:true});writeFileSync(path,text);};
  const init=(dir,files)=>{
    mkdirSync(dir,{recursive:true});
    git(dir,"init","-q","-b","main");
    git(dir,"config","user.name","Dev");git(dir,"config","user.email","dev@example.invalid");
    for(const [name,text] of Object.entries(files))write(dir+"/"+name,text);
    git(dir,"add","-A");git(dir,"commit","-q","-m","initial commit");
  };
  const porcelain=dir=>git(dir,"status","--porcelain");
  const head=dir=>git(dir,"rev-parse","HEAD").trim();

  rmSync(P,{recursive:true,force:true});
  const A=P+"/app";
  init(A,{"a.txt":"one\ntwo\nthree\n","b.txt":"b\n"});
  git(P,"init","-q","--bare","-b","main",P+"/remote.git");
  git(A,"remote","add","origin",P+"/remote.git");git(A,"push","-q","-u","origin","main");
  init(P+"/box/one",{"x.txt":"x\n"});init(P+"/box/two",{"y.txt":"y\n"});
  mkdirSync(P+"/plain",{recursive:true});
  init(P+"/leak",{"l.txt":"l\n"});
  git(P+"/leak","remote","add","origin","https://user:secret-token@127.0.0.1:9/r.git");
  init(P+"/hidden",{"h.txt":"h\n"});                           // a repository that is no registered project
  for(const [name,dir] of [["app",A],["box",P+"/box"],["plain",P+"/plain"],["leak",P+"/leak"]])await call("POST","/api/projects",{path:dir,name});

  const app=(name,input)=>tool(name,{project:"app",...input});
  const go=(name,input,onCard)=>turn(app(name,input),onCard);
  const no=()=>false,cancel=()=>"cancel";
  const oneCard=(out,what)=>assert.equal(out.cards.length,1,what+": one card, got "+JSON.stringify(out.cards));
  assert.equal(await mode("ask"),200);

  // ---- reads: nobody is asked; a repository is only one discovery lists ----
  const reads=await turn("seq "+JSON.stringify([
    ["git_status",{project:"app"}],["git_status",{project:"box"}],["git_status",{project:"box",repo:"one"}],["git_status",{project:"box",repo:"./two/"}],
    ["git_status",{project:"box",repo:"three"}],["git_status",{project:"plain"}],["git_status",{project:"nope"}],["git_status",{}],
    ["git_status",{project:"app",repo:"../box/one"}],["git_status",{project:"app",repo:P+"/box/one"}],["git_status",{project:"box",repo:"one/../../app"}],
    ["git_status",{project:"box",repo:P+"/hidden"}],["git_status",{project:"app",repo:5}],["git_status",{project:P+"/app"}],
    ["git_log",{project:"app"}],["git_log",{project:"app",max:1}],["git_log",{project:"app",max:101}],["git_log",{project:"app",skip:-1}],["git_log",{project:"box"}],
    ["git_diff",{project:"app"}],["git_diff",{project:"app",to:"HEAD"}],["git_diff",{project:"app",file:"a.txt",to:"HEAD"}],["git_diff",{project:"app",from:"HEAD",file:"a.txt"}],
    ["git_diff",{project:"app",from:"-x"}],["git_branches",{project:"app"}],["git_branches",{project:"plain"}],
  ]));
  assertNoCard(reads,"reads");
  for(const text of reads.results){
    assert.ok(!text.includes("dev@example.invalid"),"an author e-mail reached an answer: "+text.slice(0,200));
    assert.ok(!text.includes("h.txt")&&!text.includes("l.txt"),"a repository outside the project was reached");
  }
  rec("reads: status, log, diff, branches, confinement",reads);

  // ---- stage ----
  write(A+"/a.txt","one\ntwo changed\nthree\n");write(A+"/new.txt","new\n");write(A+"/b.txt","b changed\n");
  git(A,"add","b.txt");
  rec("seed: porcelain",porcelain(A));
  rec("seed: status",await turn(app("git_status",{})));
  const denied=await go("git_stage",{files:["a.txt","new.txt"]},no);oneCard(denied,"stage");rec("stage: deny",denied);
  rec("stage: stopped",{...(await go("git_stage",{files:["a.txt"]},cancel)),done:undefined});
  rec("stage: nothing changed",porcelain(A));
  rec("stage: allow",await go("git_stage",{files:["a.txt","new.txt"]}));
  rec("stage: after allow",porcelain(A));
  rec("unstage: allow",await go("git_stage",{files:["new.txt"],unstage:true}));
  rec("unstage: after",porcelain(A));
  await refusals("stage: refused","git_stage",[
    ["no files",{project:"app"}],["empty files",{project:"app",files:[]}],["files as text",{project:"app",files:"a.txt"}],["a duplicate",{project:"app",files:["a.txt","a.txt"]}],
    ["not a path",{project:"app",files:[5]}],["an unlisted file",{project:"app",files:["zzz"]}],["a parent path",{project:"app",files:["../hidden/h.txt"]}],
    ["an absolute path",{project:"app",files:[P+"/hidden/h.txt"]}],["201 files",{project:"app",files:Array.from({length:201},(_,i)=>"f"+i)}],
    ["unstaging what is not staged",{project:"app",files:["new.txt"],unstage:true}],["staging what is staged",{project:"app",files:["b.txt"]}],
    ["unstage not a boolean",{project:"app",files:["a.txt"],unstage:"yes"}],["a repo that is not listed",{project:"app",files:["a.txt"],repo:"hidden"}],
  ],async()=>porcelain(A));

  // ---- discard and its undo ----
  write(A+"/c.txt","c\n");
  const big=Buffer.alloc(21*1024*1024,1);writeFileSync(A+"/big.bin",big);
  const discardCard=await go("git_discard",{files:["c.txt","big.bin"]},no);oneCard(discardCard,"discard");rec("discard: deny (card names what is not kept)",discardCard);
  rec("discard: stopped",{...(await go("git_discard",{files:["c.txt"]},cancel)),done:undefined});
  rec("discard: nothing changed",porcelain(A));
  const discarded=await go("git_discard",{files:["c.txt","new.txt"]});
  rec("discard: allow",discarded);
  rec("discard: after",porcelain(A));
  const undoId=discarded.results[0].match(/"id": "([^"]+)"/)?.[1];
  assert.ok(undoId,"the discard answers an undo id: "+discarded.results[0]);
  const undo=async(input,onCard)=>turn(app("git_undo",input),onCard);
  rec("undo discard: deny",await undo({kind:"discard",id:undoId},no));
  rec("undo discard: allow",await undo({kind:"discard",id:undoId}));
  rec("undo discard: after",porcelain(A));
  write(A+"/d.txt","d\n");
  const again=(await go("git_discard",{files:["d.txt"]})).results[0].match(/"id": "([^"]+)"/)?.[1];
  write(A+"/d.txt","someone wrote here meanwhile\n");
  rec("undo discard: a file changed since",await undo({kind:"discard",id:again}));
  rec("undo discard: after the refusal",porcelain(A));
  await refusals("undo: refused","git_undo",[
    ["no kind",{project:"app"}],["a bad kind",{project:"app",kind:"push"}],["no id",{project:"app",kind:"discard"}],["an unknown id",{project:"app",kind:"discard",id:"nope"}],
    ["no hash",{project:"app",kind:"commit"}],["a hash that is not hex",{project:"app",kind:"commit",hash:"zzzzzzzz"}],["a hash that is not the last commit",{project:"app",kind:"commit",hash:"0123456789"}],
    ["the first commit",{project:"app",kind:"commit",hash:head(A)}],
  ],async()=>porcelain(A));

  // ---- commit ----
  rm(A+"/d.txt");rm(A+"/big.bin");
  git(A,"add","a.txt");
  write(A+"/.git/hooks/pre-commit","#!/bin/sh\nexit 0\n");chmodSync(A+"/.git/hooks/pre-commit",0o755);
  const cd=await go("git_commit",{message:"Change a and b"},no);oneCard(cd,"commit");rec("commit: deny (card names the staged files and the hook)",cd);
  rec("commit: stopped",{...(await go("git_commit",{message:"x"},cancel)),done:undefined});
  rec("commit: nothing changed",[porcelain(A),git(A,"log","--oneline").split("\n").length]);
  rec("commit: staged state changed while the card waited",await go("git_commit",{message:"Racing"},async()=>{git(A,"add","new.txt");return true;}));
  rec("commit: after the race",[porcelain(A),git(A,"log","--oneline").split("\n").length]);
  rec("commit: allow",await go("git_commit",{message:"Change a and b"}));
  rec("commit: after",[porcelain(A),git(A,"log","--format=%s").trim()]);
  write(A+"/e.txt","e\n");git(A,"add","e.txt");
  rec("commit: amend with sign-off",await go("git_commit",{message:"Change a, b and e",amend:true,signoff:true}));
  rec("commit: log message",git(A,"log","-1","--format=%B"));
  await refusals("commit: refused","git_commit",[
    ["no message",{project:"app"}],["a blank message",{project:"app",message:"  "}],["a message that is not text",{project:"app",message:5}],
    ["a message too long",{project:"app",message:"m".repeat(20001)}],["amend not a boolean",{project:"app",message:"x",amend:"yes"}],["nothing staged",{project:"app",message:"x"}],
  ],async()=>porcelain(A));
  const last=head(A);
  rec("undo commit: deny",await undo({kind:"commit",hash:last},no));
  rec("undo commit: allow",await undo({kind:"commit",hash:last}));
  rec("undo commit: after (changes staged again)",[porcelain(A),git(A,"log","--format=%s").trim()]);
  git(A,"commit","-q","-m","Change a, b and e");

  // ---- sync: fetch, pull, push (a push is a hard limit) ----
  const other=P+"/other";
  git(P,"clone","-q",P+"/remote.git",other);git(other,"config","user.name","Dev");git(other,"config","user.email","dev@example.invalid");
  write(other+"/upstream.txt","from elsewhere\n");git(other,"add","-A");git(other,"commit","-q","-m","Upstream commit");git(other,"push","-q","origin","main");
  rec("fetch: deny",await go("git_sync",{action:"fetch"},no));
  rec("fetch: allow",await go("git_sync",{action:"fetch"}));
  rec("pull: deny",await go("git_sync",{action:"pull"},no));
  rec("pull: stopped",{...(await go("git_sync",{action:"pull"},cancel)),done:undefined});
  rec("pull: nothing changed",git(A,"log","--format=%s").trim());
  rec("pull: allow",await go("git_sync",{action:"pull"}));
  rec("pull: after",git(A,"log","--format=%s").trim());
  const push=await go("git_sync",{action:"push"},no);oneCard(push,"push");rec("push: deny (card lists the commits and the target)",push);
  rec("push: remote untouched",git(P+"/remote.git","log","--format=%s","main").trim());
  write(A+"/f.txt","f\n");git(A,"add","f.txt");git(A,"commit","-q","-m","Local commit");
  rec("push: head moved while the card waited",await go("git_sync",{action:"push"},async()=>{write(A+"/g.txt","g\n");git(A,"add","g.txt");git(A,"commit","-q","-m","Raced commit");return true;}));
  rec("push: after the race",git(P+"/remote.git","log","--format=%s","main").trim());
  rec("push: allow",await go("git_sync",{action:"push"}));
  rec("push: after",git(P+"/remote.git","log","--format=%s","main").trim());
  await refusals("sync: refused","git_sync",[
    ["no action",{project:"app"}],["a bad action",{project:"app",action:"force-push"}],["rebase on a push",{project:"app",action:"push",rebase:true}],["rebase not a boolean",{project:"app",action:"pull",rebase:"yes"}],
    ["nothing to push",{project:"app",action:"push"}],["a repo that is not listed",{project:"app",action:"push",repo:"hidden"}],
  ],async()=>git(P+"/remote.git","log","--format=%s","main").trim());
  // A remote URL can carry a token: it never reaches an answer.
  const leak=await turn(tool("git_sync",{project:"leak",action:"fetch"}));
  assert.ok(!leak.results.join("\n").includes("secret-token"),"a remote URL's token reached an answer: "+leak.results.join("\n"));
  rec("fetch: a failing remote hides its URL",leak);

  // ---- branches and stashes ----
  rec("branch: create",await go("git_branch",{action:"create",name:"topic"}));
  rec("branch: create from",await go("git_branch",{action:"create",name:"side",from:"main"},no));
  rec("branch: switch",await go("git_branch",{action:"switch",name:"topic"}));
  rec("branch: after switch",git(A,"branch","--show-current").trim());
  write(A+"/topic.txt","t\n");git(A,"add","-A");git(A,"commit","-q","-m","Topic only");
  rec("branch: switch back",await go("git_branch",{action:"switch",name:"main"}));
  rec("branch: delete an unmerged branch is refused",await go("git_branch",{action:"delete",name:"topic"}));
  rec("branch: force-delete: deny",await go("git_branch",{action:"delete",name:"topic",force:true},no));
  rec("branch: after the refusals",git(A,"branch","--format=%(refname:short)").trim());
  rec("branch: delete: allow",await go("git_branch",{action:"delete",name:"topic",force:true}));
  rec("branch: after delete",git(A,"branch","--format=%(refname:short)").trim());
  await refusals("branch: refused","git_branch",[
    ["no action",{project:"app",name:"x"}],["no name",{project:"app",action:"create"}],["a name starting with a plus",{project:"app",action:"create",name:"+main"}],
    ["a name with a range",{project:"app",action:"create",name:"a..b"}],["an existing branch",{project:"app",action:"create",name:"main"}],["the current branch",{project:"app",action:"delete",name:"main"}],
    ["an unknown branch",{project:"app",action:"switch",name:"nope"}],["force not a boolean",{project:"app",action:"delete",name:"x",force:"yes"}],
  ],async()=>git(A,"branch","--format=%(refname:short)").trim());
  write(A+"/a.txt","one\ntwo changed\nthree\nstash me\n");
  rec("stash: save: deny",await go("git_stash",{action:"save",message:"wip"},no));
  rec("stash: save",await go("git_stash",{action:"save",message:"wip"}));
  rec("stash: after save",[porcelain(A),git(A,"stash","list","--format=%gs").trim()]);
  rec("stash: apply",await go("git_stash",{action:"apply",index:0}));
  rec("stash: after apply",[porcelain(A),git(A,"stash","list","--format=%gs").trim()]);
  git(A,"checkout","--","a.txt");
  rec("stash: pop",await go("git_stash",{action:"pop",index:0}));
  rec("stash: drop nothing",await go("git_stash",{action:"drop",index:0}));
  git(A,"checkout","--","a.txt");
  await refusals("stash: refused","git_stash",[
    ["no action",{project:"app"}],["a bad action",{project:"app",action:"clear"}],["an index that is not whole",{project:"app",action:"apply",index:1.5}],["an unknown entry",{project:"app",action:"drop",index:7}],
  ],async()=>git(A,"stash","list").trim());

  // ---- history: merge, cherry-pick, revert, tag, abort, continue ----
  git(A,"checkout","-q","-b","side");write(A+"/side.txt","s\n");git(A,"add","-A");git(A,"commit","-q","-m","Side commit");
  git(A,"checkout","-q","main");
  const sideTip=git(A,"rev-parse","side").trim();
  rec("merge: deny (card names the source commit)",await go("git_history",{action:"merge",source:"side"},no));
  rec("merge: source moved while the card waited",await go("git_history",{action:"merge",source:"side"},async()=>{git(A,"checkout","-q","side");write(A+"/side2.txt","s2\n");git(A,"add","-A");git(A,"commit","-q","-m","Side moved");git(A,"checkout","-q","main");return true;}));
  rec("merge: nothing merged",git(A,"log","--format=%s","-3").trim());
  rec("merge: allow",await go("git_history",{action:"merge",source:"side"}));
  rec("merge: after",git(A,"log","--format=%s","-3").trim());
  git(A,"checkout","-q","-b","conflict","HEAD~2");write(A+"/a.txt","conflicting\n");git(A,"commit","-q","-am","Conflicting change");git(A,"checkout","-q","main");
  const merged=await go("git_history",{action:"merge",source:"conflict"});
  rec("merge: stops on a conflict and says how to go on",merged);
  rec("merge: conflict state",porcelain(A));
  rec("continue: files still in conflict",await go("git_history",{action:"continue"}));
  rec("merge: another history call while one is under way",await go("git_history",{action:"tag",name:"v0"}));
  rec("abort: deny",await go("git_history",{action:"abort"},no));
  rec("abort: allow",await go("git_history",{action:"abort"}));
  rec("abort: after",porcelain(A));
  const pickHash=git(A,"rev-parse","conflict").trim();
  rec("cherry-pick: deny",await go("git_history",{action:"cherry_pick",hash:pickHash.slice(0,10)},no));
  rec("revert: allow",await go("git_history",{action:"revert",hash:head(A)}));
  // Merge parents can have the same timestamp in a fast fixture. Compare the main branch's history.
  rec("revert: after",git(A,"log","--first-parent","--format=%s","-2").trim());
  rec("tag: allow",await go("git_history",{action:"tag",name:"v1"}));
  rec("tag: after",git(A,"tag","--list").trim());
  rec("tag: at a commit",await go("git_history",{action:"tag",name:"v0.9",at:git(A,"rev-parse","HEAD~3").trim()}));
  await refusals("history: refused","git_history",[
    ["no action",{project:"app"}],["a bad action",{project:"app",action:"rebase"}],["a merge with no source",{project:"app",action:"merge"}],
    ["merging the current branch",{project:"app",action:"merge",source:"main"}],["an unknown source",{project:"app",action:"merge",source:"nope"}],["a tag as a source",{project:"app",action:"merge",source:"v1"}],
    ["a source that starts with a plus",{project:"app",action:"merge",source:"+side"}],["a pick with no hash",{project:"app",action:"cherry_pick"}],["a hash that is not hex",{project:"app",action:"revert",hash:"zzzzzzz"}],
    ["an unknown hash",{project:"app",action:"revert",hash:"0123456789"}],["a tag with no name",{project:"app",action:"tag"}],["a tag that exists",{project:"app",action:"tag",name:"v1"}],
    ["an argument that does not apply",{project:"app",action:"abort",source:"side"}],["abort with nothing under way",{project:"app",action:"abort"}],
    ["continue with nothing under way",{project:"app",action:"continue"}],
  ],async()=>[porcelain(A),git(A,"tag","--list").trim()]);

  // ---- Full mode: no card for ordinary writes; a push is a hard limit and still asks ----
  assert.equal(await mode("full"),200);
  write(A+"/full.txt","full\n");
  const quiet=await go("git_stage",{files:["full.txt"]});assertNoCard(quiet,"full mode stage");rec("full: stage needs no card",quiet);
  const quietCommit=await go("git_commit",{message:"Full mode commit"});assertNoCard(quietCommit,"full mode commit");rec("full: commit needs no card",quietCommit);
  const fullPush=await go("git_sync",{action:"push"},no);oneCard(fullPush,"push in full mode");rec("full: a push still asks",fullPush);
  rec("full: remote untouched",git(P+"/remote.git","log","--format=%s","main").trim());
  assert.equal(await mode("ask"),200);
  return kit.log;
},{scrub});

function rm(path){rmSync(path,{force:true});}
