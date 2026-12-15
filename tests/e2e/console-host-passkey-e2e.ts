/** Windows HTTP/WS-only tests against a Mac-built Console Host in synthetic developer mode.
 * PPM_CONSOLE_HOST_EXE=... PPM_TEST_ROOT=D:/... bun tests/e2e/console-host-passkey-e2e.ts
 * Never opens PPM databases, native input, a browser profile, or the live desktop. */
import { spawn } from "node:child_process";
import { mkdirSync, mkdtempSync } from "node:fs";
import { createInterface } from "node:readline";
import { connect as pipeConnect, createServer } from "node:net";
import { join } from "node:path";
import { ServiceTransport } from "../../src/web/remote-viewer/transport/service-transport";
import { memoryPinStore } from "../../src/web/remote-viewer/transport/service-key-pins";
import { SoftwareAuthenticator } from "./console-host-passkey-authenticator";
import { PASSKEY_FAILURE_TEXT } from "../../src/web/remote-viewer/console-host/passkey-failure";

if (process.platform !== "win32" || !process.env.PPM_CONSOLE_HOST_EXE || !process.env.PPM_TEST_ROOT) throw new Error("Set the scratch root and Windows developer binary");
mkdirSync(process.env.PPM_TEST_ROOT, { recursive: true });
const root = mkdtempSync(join(process.env.PPM_TEST_ROOT, "passkeys-"));
for (const d of ["home", "ppm", "state"]) mkdirSync(join(root, d));
const port = await new Promise<number>(resolve => { const s=createServer(); s.listen(0,"127.0.0.1",()=>{const p=(s.address() as {port:number}).port; s.close(()=>resolve(p));}); });
const origin = `http://localhost:${port}`;
const pipe = `\\\\.\\pipe\\ppm314-${process.pid}`;
const service = spawn(process.env.PPM_CONSOLE_HOST_EXE, ["dev", "--state", join(root,"state"), "--port", String(port), "--pipe", pipe, "--screen", "synthetic", "--codec", "jpeg"], {
  windowsHide:true, stdio:["pipe","pipe","pipe"], env:{...process.env,HOME:join(root,"home"),USERPROFILE:join(root,"home"),PPM_HOME:join(root,"ppm"),PPM_RS_HOME:join(root,"ppm")},
});
let ready: {directCode:string;relayCode:string} | undefined;
createInterface({input:service.stdout!}).on("line",line=>{try{const e=JSON.parse(line);if(e.event==="ready")ready=e;}catch{}});
service.stderr!.on("data",()=>{}); // Never print credential/code-bearing service output.
const bridge = Bun.serve<{pipe?:ReturnType<typeof pipeConnect>;buf:Buffer}>({hostname:"127.0.0.1",port:0,
  fetch(req,s){return s.upgrade(req,{data:{buf:Buffer.alloc(0)}})?undefined:new Response("not found",{status:404});},
  websocket:{open(ws){const p=pipeConnect(pipe);ws.data.pipe=p;p.on("data",chunk=>{let b=Buffer.concat([ws.data.buf,chunk]);while(b.length>=4){const n=b.readUInt32BE();if(n>4194304||!n){ws.close();return;}if(b.length<n+4)break;ws.send(b.subarray(4,n+4));b=b.subarray(n+4);}ws.data.buf=b;});p.on("error",()=>ws.close());p.on("close",()=>ws.close());},
    message(ws,m){if(typeof m==="string")return;const b=Buffer.from(m),h=Buffer.alloc(4);h.writeUInt32BE(b.length);ws.data.pipe?.write(Buffer.concat([h,b]));},close(ws){ws.data.pipe?.destroy();}},
});
const relayOrigin=`http://localhost:${bridge.port}`;
const connections:ServiceTransport[]=[];
async function until(fn:()=>boolean){for(let i=0;i<300;i++){if(fn())return;await Bun.sleep(20);}throw new Error("scratch handshake timed out");}
function client(a:SoftwareAuthenticator,path:"direct"|"relay",signer=a.sign){
  let state="",reason=""; const messages:any[]=[];
  const pageOrigin=path==="direct"?origin:relayOrigin;
  const t=new ServiceTransport({path,pageOrigin,url:path==="direct"?`ws://localhost:${port}/ws`:`ws://localhost:${bridge.port}/`,pins:memoryPinStore(),signer,creator:a.create,
    socketFactory:url=>new WebSocket(url,{headers:{Origin:pageOrigin}}) as any}, {onState:(s,d)=>{state=s;reason=d??"";},onMessage:m=>messages.push(m)});
  connections.push(t); void t.connect(); return {t,state:()=>state,reason:()=>reason,messages};
}
let passed=0;
function check(ok:boolean,name:string){if(!ok)throw new Error(name);passed++;console.log(`PASS ${name}`);}
async function scan(a:SoftwareAuthenticator,path:"direct"|"relay",name:string,expected="session",signer=a.sign){
  const c=client(a,path,signer); await until(()=>c.state()==="needs-enroll"||c.state()==="closed");
  if(c.state()==="closed")throw new Error(`${name}: closed before scan`);
  await c.t.scan(); await until(()=>c.state()==="session"||c.state()==="closed");
  check(expected==="session"?c.state()==="session":c.reason()===expected,name);
  if(expected!=="session")check(!!PASSKEY_FAILURE_TEXT[expected],`${expected} has a user explanation`);
  c.t.close(); await Bun.sleep(60);
  return c;
}
try{
  await until(()=>!!ready);
  const a=await new SoftwareAuthenticator(origin).init();
  const c=client(a,"direct");await until(()=>c.state()==="needs-enroll");await c.t.enroll(ready!.directCode,"scratch synced");
  await c.t.send({t:"enroll-code-request",path:"direct"});await until(()=>c.messages.some(m=>m.t==="enroll-code"));
  const invite=c.messages.find(m=>m.t==="enroll-code");check(invite.path==="direct","direct Add a device code names the current door");c.t.close();
  const invited=await new SoftwareAuthenticator(origin).init();const newcomer=client(invited,"direct");await until(()=>newcomer.state()==="needs-enroll");await newcomer.t.enroll(invite.code,"scratch invited");check(newcomer.state()==="session","direct code enrols a second device without admin");
  await newcomer.t.send({t:"enroll-code-request",path:"direct"});await until(()=>newcomer.messages.some(m=>m.t==="enroll-code"));
  const recoveryCode=newcomer.messages.find(m=>m.t==="enroll-code").code;newcomer.t.close();
  await scan(a,"direct","synced BE/BS zero counter on new browser without a pin");
  a.crossOrigin=true;a.topOrigin="https://ppm.example";await scan(a,"direct","same credential framed in PPM");a.crossOrigin=false;a.topOrigin=undefined;
  a.zeroCount=false;await scan(a,"direct","synced nonzero counter");a.zeroCount=true;await scan(a,"direct","synced counter returns to zero");
  a.origin=`http://localhost:${port+1}`;await scan(a,"direct","different signed origin rejected","auth-origin");a.origin=origin;
  await scan(a,"direct","invalid signature rejected","auth-signature",async o=>({...await a.sign(o),signature:"AA"}));
  await scan(a,"direct","fresh signature with wrong challenge rejected","auth-challenge",o=>a.sign({...o,challenge:new Uint8Array(32)}));
  await scan(a,"direct","successful login resets consecutive failure count");
  const unknown=await new SoftwareAuthenticator(origin).init();unknown.userHandle=a.userHandle;const rejected=await scan(unknown,"direct","unregistered credential rejected","auth-unknown-credential");
  await rejected.t.enroll(recoveryCode,"scratch recovery");check(rejected.state()==="session","enrol action reconnects after a rejected passkey");rejected.t.close();
  a.flags=0x10;await scan(a,"direct","BS without BE rejected","auth-backup-flags");a.flags=0x18;
  await scan(a,"relay","direct passkey cannot cross to relay","auth-wrong-path");
  const r=await new SoftwareAuthenticator(relayOrigin).init();const rc=client(r,"relay");await until(()=>rc.state()==="needs-enroll");await rc.t.enroll(ready!.relayCode,"scratch relay");
  await rc.t.send({t:"enroll-code-request",path:"direct"});await until(()=>rc.messages.some(m=>m.t==="blocked"));check(rc.messages.some(m=>m.t==="blocked"&&m.reason==="needs-direct"),"relay cannot issue a direct invitation");rc.t.close();
  await scan(r,"relay","synced relay credential on new browser");r.zeroCount=false;await scan(r,"relay","relay nonzero counter");r.zeroCount=true;await scan(r,"relay","relay counter returns to zero");
  r.crossOrigin=true;r.topOrigin="https://other.example";await scan(r,"relay","relay inside another origin is rejected","auth-origin");
  console.log(`${passed} checks passed; synthetic screen only; no native input sent.`);
}finally{
  for(const c of connections)c.close();bridge.stop(true);service.stdin!.end("quit\n");await Bun.sleep(500);if(service.exitCode===null)service.kill();
}
