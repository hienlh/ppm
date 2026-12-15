/** Real Windows Rust/Console Host APIs, software WebAuthn, deterministic model, real approval UI. */
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, openSync, writeFileSync, readFileSync } from "node:fs";
import { join, resolve, extname } from "node:path";
import { pathToFileURL } from "node:url";
import { createServer } from "node:net";
import { createInterface } from "node:readline";
import { Database } from "bun:sqlite";
import { ServiceTransport } from "../../src/web/remote-viewer/transport/service-transport";
import { memoryPinStore } from "../../src/web/remote-viewer/transport/service-key-pins";
import { SoftwareAuthenticator } from "./console-host-passkey-authenticator";

assert.equal(process.platform,"win32");
const need=(k:string)=>process.env[k]||assert.fail(k+" required");
const rootBase=need("PPM_TEST_ROOT");assert.match(rootBase,/^D:[/\\]/i);mkdirSync(rootBase,{recursive:true});
const root=mkdtempSync(join(rootBase,"assistant-"));
for(const d of ["home","ppm","state","tmp","browser"])mkdirSync(join(root,d));
mkdirSync(join(root,"ppm","assistant","ppm"),{recursive:true});
const cli=join(root,"scratch-model.cmd");
writeFileSync(cli,`@echo off\r\n"${process.execPath}" "${resolve(import.meta.dirname,"fixtures/passkey-owner-cli.mjs")}" %*\r\n`);
const memory=()=>Number(execFileSync("powershell.exe",["-NoProfile","-Command","(Get-CimInstance Win32_OperatingSystem).FreeVirtualMemory"],{encoding:"utf8",windowsHide:true}).trim())/1024**2;
assert.ok(memory()>10,"more than 10 GB free commit required");
const freePort=()=>new Promise<number>(r=>{const s=createServer();s.listen(0,"127.0.0.1",()=>{const p=(s.address() as any).port;s.close(()=>r(p));});});
const port=await freePort(),nativePort=await freePort(),base=`http://127.0.0.1:${port}`,origin=`http://localhost:${nativePort}`;
const prefix=`\\\\.\\pipe\\ppm315-assistant-${process.pid}`;
const env:NodeJS.ProcessEnv={SystemRoot:process.env.SystemRoot,WINDIR:process.env.WINDIR,PATH:process.env.PATH,
  HOME:join(root,"home"),USERPROFILE:join(root,"home"),APPDATA:join(root,"home","AppData"),LOCALAPPDATA:join(root,"home","Local"),
  PPM_HOME:join(root,"ppm"),PPM_RS_HOME:join(root,"ppm"),TEMP:join(root,"tmp"),TMP:join(root,"tmp"),
  PPM_CONSOLE_HOST_TEST_PIPES:prefix,PPM_RS_CLAUDE_SDK_HOST:"0",PPM_RS_CLAUDE_CLI:cli,
  HTTP_PROXY:"http://127.0.0.1:9",HTTPS_PROXY:"http://127.0.0.1:9",NO_PROXY:"localhost,127.0.0.1"};
const children:ReturnType<typeof spawn>[]=[],viewers:ServiceTransport[]=[];
let context:any,ui:ReturnType<typeof Bun.serve>|undefined,ws:WebSocket|undefined,db:Database|undefined,lowMemory=false;
const killOwn=()=>{
  const own=children.filter(c=>c.exitCode===null&&c.signalCode===null).map(c=>c.pid!).filter(Boolean);
  if(!own.length)return;
  try{
    const rows=JSON.parse(execFileSync("powershell.exe",["-NoProfile","-Command","Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId | ConvertTo-Json -Compress"],{encoding:"utf8",windowsHide:true}));
    for(let i=0;i<own.length;i++)for(const r of rows)if(r.ParentProcessId===own[i]&&!own.includes(r.ProcessId))own.push(r.ProcessId);
  }catch{}
  for(const pid of own.reverse())try{process.kill(pid);}catch{}
};
const watchdog=setInterval(()=>{if(memory()<=10){lowMemory=true;killOwn();}},5000);
const until=async(label:string,fn:()=>unknown|Promise<unknown>,ms=30000)=>{const end=Date.now()+ms;while(Date.now()<end){assert.ok(!lowMemory,"memory floor reached");const v=await fn();if(v)return v;await Bun.sleep(100);}throw Error("Timed out: "+label);};
const check=(ok:unknown,label:string)=>{assert.ok(ok,label);console.log("PASS "+label);};
try{
  const log=openSync(join(root,"server.log"),"a");
  const server=spawn(need("PPM_RS_BINARY"),["__serve__",String(port),"127.0.0.1"],{cwd:root,env,stdio:["ignore",log,log],windowsHide:true});children.push(server);
  await until("server health",()=>fetch(base+"/api/health").then(r=>r.ok,()=>false));
  db=new Database(join(root,"ppm","ppm-rs.db"));
  db.exec("PRAGMA busy_timeout=5000; UPDATE extension_catalog SET enabled=0");
  const token=(db.query("SELECT token FROM auth").get() as any).token;
  const headers={Authorization:`Bearer ${token}`,"Content-Type":"application/json"};
  const get=async(path:string)=>{const r=await fetch(base+path,{headers});const b=await r.json() as any;assert.ok(r.ok,`${path}: ${b.error}`);return b.data;};
  const key=(await get("/api/console-host/owner-public-key")).publicKey;
  check((await fetch(base+"/api/console-host/passkeys")).status===401,"unauthenticated HTTP list refused");
  check((await fetch(base+"/api/console-host/passkeys",{headers:{Authorization:"Bearer other-owner"}})).status===401,"other owner HTTP list refused");
  check((await fetch(base+"/api/assistant-mcp",{method:"POST",headers:{"Content-Type":"application/json"},body:'{"jsonrpc":"2.0","id":1,"method":"tools/list"}'})).status===401,"unauthenticated Assistant MCP refused");
  let ready:any;
  const native=spawn(need("PPM_CONSOLE_HOST_EXE"),["dev","--state",join(root,"state"),"--port",String(nativePort),"--pipe",prefix+"-relay","--control-pipe",prefix+"-control","--owner-public-key",key,"--screen","synthetic","--codec","jpeg"],{env,stdio:["pipe","pipe","pipe"],windowsHide:true});children.push(native);
  createInterface({input:native.stdout!}).on("line",line=>{try{const e=JSON.parse(line);if(e.event==="ready")ready=e;}catch{}});native.stderr!.on("data",()=>{});
  await until("synthetic service",()=>ready);
  const auth=await new SoftwareAuthenticator(origin).init();let state="";
  const viewer=new ServiceTransport({path:"direct",pageOrigin:origin,url:`ws://localhost:${nativePort}/ws`,pins:memoryPinStore(),signer:auth.sign,creator:auth.create,socketFactory:url=>new WebSocket(url,{headers:{Origin:origin}}) as any},{onState:s=>{state=s;},onMessage:()=>{}});viewers.push(viewer);void viewer.connect();
  await until("enrol",()=>state==="needs-enroll");await viewer.enroll(ready.directCode,"Scratch synced phone");
  const rows=(await get("/api/console-host/passkeys")).passkeys;
  check(rows.length===1&&rows[0].synced===true,"PPM owner lists actual software passkey through signed challenge");
  db.query("INSERT OR REPLACE INTO settings(key,value) VALUES('assistant',?)").run(JSON.stringify({permission_mode:"full",settings_tools:true}));
  const id=crypto.randomUUID();db.query("INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?,?,?,?)").run(id,"claude","Passkey removal scratch",new Date().toISOString());
  const frames:any[]=[];ws=new WebSocket(base.replace("http:","ws:")+`/ws/project/__assistant__/chat/${id}?providerId=claude&token=${encodeURIComponent(token)}`);
  ws.onmessage=e=>{const f=JSON.parse(String(e.data));frames.push(f);console.log("Assistant event: "+f.type);if(f.type==="error")console.log(String(f.message??f.error).replace(/[a-f0-9]{64}/gi,"[redacted]"));};await until("Assistant socket",()=>ws!.readyState===WebSocket.OPEN);
  ws.send(JSON.stringify({type:"message",content:`PPM315_REMOVE ${rows[0].id}`}));
  const card:any=await until("removal card",()=>{assert.ok(!frames.some(f=>f.type==="error"),"Assistant startup failed");return frames.find(f=>f.type==="approval_request"&&f.tool==="remote_desktop_passkey_remove");},60000);
  check(card.summary.warning.includes("every device")&&card.summary.warning.includes("synced"),"real removal card warns about every synced copy");
  check(!card.remember,"card offers no remembered approval");
  check((await get("/api/console-host/passkeys")).passkeys.length===1,"Full mode has not removed before approval");
  writeFileSync(join(root,"removal-card.json"),JSON.stringify(card,null,2));
  const dir=resolve(need("PPM_CARD_UI_DIR"));
  ui=Bun.serve({hostname:"127.0.0.1",port:0,async fetch(req){const p=new URL(req.url).pathname;
    if(p==="/card.json")return Response.json(card);
    if(p==="/answer"){const a=await req.json();ws!.send(JSON.stringify({type:"approval_response",...a}));return Response.json({ok:true});}
    if(p==="/api/assistant/settings")return Response.json({ok:true,data:{settings:{persona:{name:"Miu"}}}});
    const file=resolve(dir,"."+(p==="/"?"/index.html":p));if(!file.startsWith(dir+"\\")&&!file.startsWith(dir+"/"))return new Response("not found",{status:404});
    try{return new Response(readFileSync(file),{headers:{"Content-Type":({".html":"text/html",".js":"text/javascript",".css":"text/css"} as any)[extname(file)]??"application/octet-stream"}});}catch{return new Response("not found",{status:404});}
  }});
  const {chromium}=await import(pathToFileURL(need("PPM_PLAYWRIGHT_MODULE")).href);
  context=await chromium.launchPersistentContext(join(root,"browser"),{headless:true,channel:"chrome",env:{...process.env,TEMP:join(root,"tmp"),TMP:join(root,"tmp")}});
  const page=await context.newPage();const errors:string[]=[];page.on("pageerror",(e:Error)=>errors.push(e.message));
  for(const [label,width,height] of [["desktop",1280,900],["phone",390,844]] as const){await page.setViewportSize({width,height});await page.goto(`http://127.0.0.1:${ui.port}`);await page.locator("[data-approval-request]").waitFor();await page.screenshot({path:join(root,`removal-card-${label}.png`)});}
  await page.getByRole("button",{name:"Allow",exact:true}).click();
  await until("removal after card",async()=>(await get("/api/console-host/passkeys")).passkeys.length===0);
  check(true,"only browser approval lets the Assistant remove the passkey");
  await until("revoked viewer",()=>state==="closed");check(true,"actual active viewer revoked");
  assert.deepEqual(errors,[]);writeFileSync(join(root,"results.json"),JSON.stringify({passed:true,fullMode:true,cardShown:true,otherWindowsAccountLogon:false},null,2));
  console.log("Artifacts: "+root);
}finally{clearInterval(watchdog);if(ws?.readyState===WebSocket.OPEN)ws.send(JSON.stringify({type:"cancel"}));ws?.close();for(const v of viewers)v.close();await context?.close();ui?.stop(true);db?.close();killOwn();}
