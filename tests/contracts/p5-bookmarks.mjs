// Run inside the disposable two-listener namespace with independent, empty data homes.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdirSync, writeFileSync, mkdtempSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";


const listeners = [
  [8305, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8303, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];
const clients = listeners.map(([port, home, file, query]) => {
  assert(home?.startsWith("/scratch/"), "run in the scratch namespace");
  const db = new Database(join(home,file), {readonly:true});
  const {token} = db.query(query).get();
  db.close();
  return async (path,method,body,login) => {
    const r=await fetch('http://127.0.0.1:'+port+path,{method,headers:{'Content-Type':'application/json',...(login?{Authorization:'Bearer '+token}:{})},body:body===undefined?undefined:JSON.stringify(body)});
    return [r.status,await r.json()];
  };
});
const failures=[];
async function compare(path,method='GET',body,login=true,normalize=v=>v) {
  const [a,b]=await Promise.all(clients.map(c=>c(path,method,body,login)));
  try {assert.deepEqual(normalize(b),normalize(a)); console.log('PASS',method,path);}
  catch {failures.push(path);console.log('FAIL',method,path,'HTTP',a[0],b[0]);}
}
const dir=mkdtempSync(join(tmpdir(),"bookmarks-"));
await compare("/api/projects","POST",{name:"fixture",path:dir});
const base="/api/project/fixture/chat/sessions/session-one/bookmarks";
const timestamps=value=>{
  if(Array.isArray(value?.data)) for(const row of value.data) {
    assert.match(row.createdAt,/^\d{4}-\d{2}-\d{2}T/);
    delete row.createdAt;
  }
  return value;
};
const normalize=([status,body])=>[status,timestamps(body)];
await compare(base);
await compare(base+"/bad","PUT",{label:"invalid"});
await compare(base+"/turn-0001","PUT",{label:" First ",turnN:2},true,normalize);
await compare(base+"/u:turn-0002","PUT",{label:"Other"},true,normalize);
await compare(base+"/turn-0001","PUT",{label:"Renamed"},true,normalize);
await compare(base+"/turn-0001","DELETE",undefined,true,normalize);
await compare(base+"/u:turn-0002","DELETE",undefined,true,normalize);
const effort="/api/project/fixture/chat/providers/claude/effort-status";
await compare(effort);
mkdirSync(join(dir,".claude"));
writeFileSync(join(dir,".claude/settings.json"),JSON.stringify({env:{CLAUDE_CODE_EFFORT_LEVEL:"med"},maxEffortLevel:"low",modelSettings:{"claude-haiku-4-5":{maxEffortLevel:"high"}}}));
await compare(effort+"?model=claude-haiku-4-5-20251001");
await compare(effort+"?model=unmatched");
const design="/api/project/fixture/chat/sessions/session-one/design";
await compare(design);
for (const [port,home,file] of listeners) {
  const db=new Database(join(home,file));
  try {
    const table=port===8303?"session_designs":"session_metadata";
    db.query(`INSERT INTO ${table}(session_id,design_slug) VALUES (?,?)`).run("session-one","workbench");
  } finally { db.close(); }
}
await compare(design);
for (const client of clients) {
  const [status,body]=await client(design,"GET",undefined,true);
  assert.equal(status,200);
  assert.equal(body.data.designSlug,"workbench");
}
const spec="/api/project/fixture/specs/by-session/";
mkdirSync(join(process.env.PPM_HOME,"specs"),{recursive:true});
writeFileSync(join(process.env.PPM_HOME,"specs/sessions.json"),JSON.stringify({
  "spec-chat": {projectPath:dir,slug:"chat-review",taskId:"2"},
  "other-chat": {projectPath:dir+"-other",slug:"other-spec"}
}));
const bindings=new Database(join(process.env.PPM_RS_HOME,"ppm-rs.db"));
bindings.query("INSERT INTO spec_session_bindings VALUES (?,?,?,?)").run("spec-chat","fixture","chat-review","2");
bindings.close();
await compare(spec+"unknown-session");
await compare(spec+"other-chat");
await compare(spec+"spec-chat");
for (const client of clients) {
  const [status,body]=await client(spec+"spec-chat","GET",undefined,true);
  assert.equal(status,200);
  assert.deepEqual(body.data,{slug:"chat-review",taskId:"2",providerId:null});
}
const changes=id=>"/api/project/fixture/chat/sessions/"+id+"/file-changes/count";
await compare(changes("invalid!"));
await compare(changes("no-baselines"));
for(const [port,home,file] of listeners) {
  const dirPath=join(home,"session-baselines","changed-session");
  mkdirSync(dirPath,{recursive:true});
  writeFileSync(join(dirPath,"file.json"),"{}");
}
await compare(changes("changed-session"));
for(const [port,home,file] of listeners) {
  const db=new Database(join(home,file));
  if (port===8303) db.query("INSERT INTO chat_sessions VALUES (?,?,?,?)").run("changed-session","fixture","fixture","now");
  else db.query("INSERT INTO session_metadata(session_id,project_name,project_path) VALUES (?,?,?)").run("changed-session","fixture",dir);
  db.close();
}
await compare(changes("changed-session"));
for (const client of clients) {
  const [status,body]=await client(changes("changed-session"),"GET",undefined,true);
  assert.equal(status,200);
  assert.equal(body.data.count,1);
}
const links=id=>"/api/project/fixture/chat/sessions/"+id+"/links";
const parent="parent-session", child="child-session";
for(const [port,home,file] of listeners) {
  const db=new Database(join(home,file));
  try {
    for(const id of [parent,child]) {
      if(port===8303) db.query("INSERT INTO chat_sessions VALUES (?,?,?,?)").run(id,"fixture","fixture","now");
      else db.query("INSERT INTO session_metadata(session_id,project_name,project_path,spawned_by) VALUES (?,?,?,?)").run(id,"fixture",dir,id===child?parent:null);
    }
    if(port===8303) {
      db.query("INSERT INTO chat_spawns VALUES (?,?)").run(child,parent);
      db.query("INSERT INTO chat_pairs VALUES (?,?,?)").run(child,parent,123456789);
    } else {
      mkdirSync(join(home,"session-collab"),{recursive:true});
      writeFileSync(join(home,"session-collab/pairs.json"),JSON.stringify({version:1,pairs:{[child+" "+parent]:{auto:1,extra:0,lastAt:123456789}},allowCreate:[]}));
    }
  } finally {db.close();}
}
await compare("/api/sessions-collab/approvals/expired-fixture","POST",{answer:"allow_once"});
for(const [id,body] of [[parent,{}],[child,{target:parent}],[parent,{target:null}],["missing-session",{}],["bad!",{}]]) {
  await compare("/api/project/fixture/chat/sessions/"+id+"/stop-waiting","POST",body);
}
await compare(links("bad!"));
await compare(links("unowned-session"));
await compare(links(child));
await compare(links(parent));
for(const client of clients) {
  const [,body]=await client(links(child),"GET",undefined,true);
  assert.deepEqual(body.data,[{sessionId:parent,relations:["parent","messaged"],lastInteractionAt:123456789}]);
}
const original="migrating-parent", thread="parent-canonical", worker="migrating-worker";
for(const [port,home,file] of listeners) {
  const db=new Database(join(home,file));
  if(port===8303){
    for(const id of [original,worker])db.query("INSERT INTO chat_sessions VALUES (?,?,?,?)").run(id,"fixture","fixture","now");
    db.query("INSERT INTO chat_spawns VALUES (?,?)").run(worker,original);
    db.query("INSERT INTO codex_sessions(id,thread_id) VALUES(?,?)").run(original,thread);
  } else {
    for(const id of [original,thread,worker])db.query("INSERT INTO session_metadata(session_id,project_name,project_path,spawned_by,migrated_to) VALUES(?,?,?,?,?)").run(id,"fixture",dir,id===worker?original:null,id===original?thread:null);
  }
  db.close();
}
for(const id of [thread,original,worker])await compare(links(id));
const draft="/api/project/fixture/chat/drafts/session-one";
await compare(draft);
const normalizeDraft=([status,body])=>{
  if(body.data?.updatedAt){assert.match(body.data.updatedAt,/^\d{4}-/);delete body.data.updatedAt;}
  return [status,body];
};
for(const payload of [{content:"first",attachments:"[]",voice:{path:"/tmp/uploads/clip.webm",durationSec:3}},{content:"edited"},{content:"x".repeat(51201),voice:null}]) {
  await compare(draft,"PUT",payload);
  await compare(draft,"GET",undefined,true,normalizeDraft);
}
await compare(draft,"DELETE");
await compare(draft);
const slash="/api/project/fixture/chat/slash-items";
mkdirSync(join(dir,".claude/skills/port-fixture"),{recursive:true});
writeFileSync(join(dir,".claude/skills/port-fixture/SKILL.md"),"---\nname: port-fixture\ndescription: Local fixture command\n---\nHello");
await compare(slash);
await compare(slash+"?q=port-fixture");
await compare(slash+"?q=compa");
await compare("/api/project/fixture/chat/slash-recents","POST",{name:"compact",type:"builtin"});
await compare(slash+"?q=compa");
assert.deepEqual(failures,[]);
