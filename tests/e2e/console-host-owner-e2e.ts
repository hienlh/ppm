/** Windows synthetic native service + software authenticator. Never uses real credentials/input. */
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { createInterface } from "node:readline";
import { connect, createServer } from "node:net";
import { join } from "node:path";
import { ServiceTransport } from "../../src/web/remote-viewer/transport/service-transport";
import { memoryPinStore } from "../../src/web/remote-viewer/transport/service-key-pins";
import { SoftwareAuthenticator } from "./console-host-passkey-authenticator";

assert.equal(process.platform, "win32");
const exe = process.env.PPM_CONSOLE_HOST_EXE!, output = process.env.PPM_TEST_ROOT!;
assert.ok(exe && /^D:[/\\]/i.test(output));
const memory = () => Number(execFileSync("powershell.exe", ["-NoProfile","-Command","(Get-CimInstance Win32_OperatingSystem).FreeVirtualMemory"], {encoding:"utf8",windowsHide:true}).trim()) / 1024 ** 2;
assert.ok(memory() > 10, "more than 10 GB free commit required");
mkdirSync(output, {recursive:true}); const root = mkdtempSync(join(output,"owner-"));
for (const d of ["home","state","ppm"]) mkdirSync(join(root,d));
const port = await new Promise<number>(resolve=>{const s=createServer();s.listen(0,"127.0.0.1",()=>{const p=(s.address() as any).port;s.close(()=>resolve(p));});});
const origin=`http://localhost:${port}`, prefix=`\\\\.\\pipe\\ppm315-${process.pid}`, pipe=prefix+"-control";
const owner = await crypto.subtle.generateKey({name:"ECDSA",namedCurve:"P-256"},true,["sign","verify"]) as CryptoKeyPair;
const publicKey=Buffer.from(await crypto.subtle.exportKey("raw",owner.publicKey)).toString("base64url");
const service=spawn(exe,["dev","--state",join(root,"state"),"--port",String(port),"--pipe",prefix+"-relay",
  "--control-pipe",pipe,"--owner-public-key",publicKey,"--screen","synthetic","--codec","jpeg"],{
  windowsHide:true,stdio:["pipe","pipe","pipe"],env:{...process.env,HOME:join(root,"home"),USERPROFILE:join(root,"home"),PPM_HOME:join(root,"ppm"),PPM_RS_HOME:join(root,"ppm")},
});
let ready:any;createInterface({input:service.stdout!}).on("line",line=>{try{const e=JSON.parse(line);if(e.event==="ready")ready=e;}catch{}});
service.stderr!.on("data",()=>{});
let lowMemory=false;
const watchdog=setInterval(()=>{if(memory()<=10){lowMemory=true;service.kill();}},5000);
const clients:ServiceTransport[]=[];
const until=async(fn:()=>boolean)=>{for(let i=0;i<400;i++){if(fn())return;assert.ok(!lowMemory,"memory floor reached");await Bun.sleep(25);}throw Error("scratch timeout");};
async function control(v:any):Promise<any>{return new Promise((resolve,reject)=>{const p=connect(pipe);let out="";p.setTimeout(3000,()=>p.destroy(Error("pipe timeout")));p.on("connect",()=>p.write(JSON.stringify(v)+"\n"));p.on("data",b=>{out+=b;if(out.includes("\n")){p.destroy();resolve(JSON.parse(out.trim()));}});p.on("error",reject);});}
async function signed(op:string,id="",key=owner){const c=await control({cmd:"owner-challenge",operation:op,id});assert.equal(c.ok,true);const data=JSON.stringify(["ppm-console-host-owner-v1",c.nonce,c.machineKey,op,id]);const signature=Buffer.from(await crypto.subtle.sign({name:"ECDSA",hash:"SHA-256"},key.privateKey,new TextEncoder().encode(data))).toString("base64url");return {cmd:op,id,nonce:c.nonce,signature};}
function viewer(a:SoftwareAuthenticator){let state="",reason="";const t=new ServiceTransport({path:"direct",pageOrigin:origin,url:`ws://localhost:${port}/ws`,pins:memoryPinStore(),signer:a.sign,creator:a.create,socketFactory:url=>new WebSocket(url,{headers:{Origin:origin}}) as any},{onState:(s,d)=>{state=s;reason=d??"";},onMessage:()=>{}});clients.push(t);void t.connect();return {t,state:()=>state,reason:()=>reason};}
let passed=0;function check(ok:boolean,label:string){assert.ok(ok,label);passed++;console.log("PASS "+label);}
try{
  await until(()=>!!ready);
  const auth=await new SoftwareAuthenticator(origin).init();const v=viewer(auth);await until(()=>v.state()==="needs-enroll");await v.t.enroll(ready.directCode,"Scratch synced phone");
  check(v.state()==="session","software passkey enrolled against synthetic Windows service");
  check((await control({cmd:"owner-passkeys-list"})).ok===false,"unauthenticated pipe caller refused");
  check((await control({cmd:"list-passkeys"})).ok===false,"ordinary Windows control caller cannot use admin list");
  check((await control({cmd:"bind-ppm-owner",publicKey,allPasskeys:true})).ok===false,"control caller cannot provision owner");
  const other=await crypto.subtle.generateKey({name:"ECDSA",namedCurve:"P-256"},true,["sign","verify"]) as CryptoKeyPair;
  check((await control(await signed("owner-passkeys-list","",other))).ok===false,"different owner key refused despite control-pipe access");
  const listRequest=await signed("owner-passkeys-list");const list=await control(listRequest);
  check(list.ok&&list.passkeys.length===1&&list.passkeys[0].synced===true,"provisioned owner lists synced metadata");
  check(!JSON.stringify(list).match(/publicKey|credentialId|signature|origin/),"list contains no credential material");
  check((await control(listRequest)).ok===false,"signed list replay refused");
  const p=list.passkeys[0];check(p.id.length===43&&p.door==="direct"&&p.name==="Scratch synced phone","opaque selector and door/name returned");
  const removed=await control(await signed("owner-passkey-remove",p.id));
  check(removed.ok&&removed.endedSession,"owner removal revokes active session");
  await until(()=>v.state()==="closed");
  check((await control(await signed("owner-passkeys-list"))).passkeys.length===0,"removed passkey no longer listed");
  const retry=viewer(auth);await until(()=>retry.state()==="needs-enroll");await retry.t.scan();await until(()=>retry.state()==="closed");
  check(retry.reason()==="auth-unknown-credential","same synced credential cannot authenticate after revocation");
  writeFileSync(join(root,"results.json"),JSON.stringify({passed,platform:process.platform,synthetic:true,otherWindowsAccountTested:false},null,2));
  console.log(`${passed} checks passed. Distinct Windows-account logon not simulated; cryptographic other-owner rejection tested.`);
}finally{clearInterval(watchdog);for(const c of clients)c.close();service.stdin!.end("quit\n");await Bun.sleep(400);if(service.exitCode===null)service.kill();}
