// Run inside the disposable two-listener namespace with independent, empty data homes.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdtempSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";

const project = mkdtempSync(join(tmpdir(), "contract-"));
const listeners = [
  [process.env.PPM_TS_PORT ?? 8305, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [process.env.PPM_RS_PORT ?? 8303, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];
const clients = listeners.map(([port, home, file, query]) => {
  assert(home?.startsWith("/scratch/"), "run in the scratch namespace");
  const db = new Database(join(home,file), {readonly:true});
  const {token} = db.query(query).get();
  db.close();
  return async (path,method,body,login) => {
    const r=await fetch('http://127.0.0.1:'+port+path,{method,headers:{'Content-Type':'application/json',...(login?{Authorization:'Bearer '+token}:{})},body:body===undefined?undefined:JSON.stringify(body)});
    return [r.status,r.headers.get("content-type")?.includes("application/json") ? await r.json() : await r.text()];
  };
});
const failures=[];
async function compare(path,method='GET',body,login=true,normalize=v=>v) {
  const [a,b]=await Promise.all(clients.map(c=>c(path,method,body,login)));
  try {assert.deepEqual(normalize(b),normalize(a)); console.log('PASS',method,path);}
  catch {failures.push(path);console.log('FAIL',method,path,'HTTP',a[0],b[0]);}
}
await compare('/api/auth/check','GET',undefined,false);
await compare('/api/auth/check');
await compare('/api/info');
await compare('/api/projects','POST',{path:project,name:'contract'});
await compare('/api/projects','POST',{path:project,name:'contract'});
await compare('/api/projects');
await compare('/api/project/contract/workspace');
await compare('/api/project/contract/workspace','PUT',{layout:{panels:{},grid:[]}},true,([status,v])=>[status,typeof v.data?.updatedAt]);
await compare('/api/project/contract/workspace','GET',undefined,true,([status,v])=>[status,v.data?.layout]);
await compare('/api/settings/ui-prefs','PUT',{sidebarWidth:310});
await compare('/api/settings/ui-prefs');
for(const p of ['/api/settings/theme','/api/settings/themes','/api/settings/keybindings','/api/tasks/projects','/api/project/contract/chat/sessions','/api/project/contract/tags','/api/project/contract/git/repos','/api/project/contract/specs','/api/project/contract/designs','/api/chat/sessions/running','/api/assistant/main-session','/api/assistant/waiting','/api/schedules','/api/org','/api/android/capabilities','/api/remote-desktop/capabilities','/api/web-browser/capabilities','/api/tunnel/named/status']) await compare(p);
// Voice replies (TS `voice-replies-2026-12`) are ported in ppm/89 Batch 3; until then their entry is left out.
// Learning (`learning-2026-12`, ppm/154 B, and phase D's daily card, auto-save and unused-archive questions) is ppm-rs only
// (`docs/deviations.md`): TS never asks them.
const noDates=([status,v])=>[status,JSON.parse(JSON.stringify(v,(key,val)=>["answeredAt","lastSkipAt"].includes(key)?typeof val:val))];
// The next-step box's two questions (ppm/155) and find_references' (ppm/245) only ppm-rs asks; they and the switches a new install's answers write are left out too.
const NOT_IN_TS=['voice-replies-2026-12','next-step-box-2026-12','next-step-fallback-2026-12','next-message-suggestions-2026-12','open-for-user-2026-12','learning-2026-12',
  'learning-daily-card-2026-12','learning-auto-save-2026-12','learning-unused-archive-2026-12','find-references-2026-12'];
const noVoiceReplies=([status,v])=>[status,JSON.parse(JSON.stringify(v,(key,val)=>NOT_IN_TS.includes(key)?undefined:Array.isArray(val)?val.filter(x=>!NOT_IN_TS.includes(x)&&!NOT_IN_TS.includes(x?.id)):val))];
const noNextStep=([status,v])=>[status,JSON.parse(JSON.stringify(v,(key,val)=>key==='next_step_fallback'?undefined:key==='ppm_tools'&&val&&typeof val==='object'&&!Array.isArray(val)?Object.fromEntries(Object.entries(val).filter(([t])=>t!=='next_step'&&t!=='find_references')):val))];
await compare('/api/feature-intros','GET',undefined,true,([status,v])=>noVoiceReplies(noDates([status,v])));
await compare('/api/logs/issues/summary','GET',undefined,true,([s,v])=>[s,{...v,data:v.data&&{...v.data,running:typeof v.data.running}}]);
await compare('/api/upgrade','GET',undefined,true,([s,v])=>[s,{...v,data:v.data&&{...v.data,installMethod:['bun','binary'].includes(v.data.installMethod)?'runtime':v.data.installMethod}}]);
await compare('/api/trace','GET',undefined,false);
await compare('/api/settings/ai','GET',undefined,true,noNextStep);
for(const patch of [
  {default_provider:'missing'},
  {providers:{claude:{permission_mode:'invalid'}}},
  {session_collab:{maxDepth:100}},
  {providers:{claude:{api_key:'fixture-only-1234'}}},
  {providers:{claude:{api_key:'••••1234'}}},
  {memory_warn_free_gb:2.25},
  {ppm_tools:{invalid:true}},
])await compare('/api/settings/ai','PUT',patch,true,noNextStep);
await compare('/api/settings/ai','GET',undefined,true,noNextStep);
await compare('/api/project/contract/chat/providers');
await compare('/api/project/contract/chat/prepare','POST',{providerId:'absent'});
for(const action of ['skip','skip','answer']){
  await compare('/api/feature-intros/session-tools-2026-11/'+action,'POST',{answer:'off'},true,noDates);
}
await compare('/api/feature-intros','GET',undefined,true,v=>noVoiceReplies(noDates(v)));
await compare('/api/tunnel/named/dismiss','POST',{});
await compare('/api/tunnel/named/status');
await compare('/api/org','POST',{});
for (const path of ['/api/logs/issues/summary','/api/upgrade','/api/android/capabilities','/api/remote-desktop/capabilities','/api/web-browser/capabilities','/api/tunnel/named/status']) {
  for (const method of ['POST','PUT','PATCH','DELETE']) await compare(path,method,{});
}
if(failures.length)throw Error(failures.length+' P1 contract differences');
