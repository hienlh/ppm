// Windows entry-path check against an isolated Rust binary and its web build.
// Run with Bun. Never reads live credentials or captures the desktop.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdirSync, copyFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createCipheriv, randomBytes } from "node:crypto";
import { Database } from "bun:sqlite";
import { openAccount } from "./accounts-table-helpers.mjs";
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE);
const out=resolve(process.argv[2]);
assert.ok(out.toLowerCase().startsWith("d:\\ppm-wt\\"));
const home=join(out,"home"), rust=join(out,"rust"), bin=join(out,"bin");
for(const dir of [home,rust,bin]) mkdirSync(dir,{recursive:true});
copyFileSync(process.env.PPM_RS_BINARY,join(bin,"ppm-server.exe"));
symlinkSync(process.env.PPM_RS_WEB,join(bin,"web"),"junction");
const key=randomBytes(32);writeFileSync(join(rust,"account.key"),key.toString("hex"));
const seal=(value)=>{const iv=randomBytes(12),cipher=createCipheriv("aes-256-gcm",key,iv);const data=Buffer.concat([cipher.update(JSON.stringify(value)),cipher.final()]);return `${iv.toString("hex")}:${cipher.getAuthTag().toString("hex")}:${data.toString("hex")}`;};
const port=Number(process.env.PORT??18327),base=`http://127.0.0.1:${port}`;
const env={...process.env,HOME:home,USERPROFILE:home,PPM_HOME:join(home,"ppm"),PPM_RS_HOME:rust,PPM_RS_PORT:String(port),HTTPS_PROXY:"http://127.0.0.1:9",HTTP_PROXY:"http://127.0.0.1:9",NO_PROXY:"127.0.0.1,localhost"};
const child=spawn(join(bin,"ppm-server.exe"),[],{cwd:out,env,windowsHide:true,stdio:"ignore"});
let browser,db;
try {
  for(let i=0;;i++) {if(await fetch(base+"/api/health").then(r=>r.ok,()=>false))break;assert.ok(i<200,"isolated server starts");await Bun.sleep(100);}
  db=new Database(join(rust,"ppm-rs.db"));
  const token=db.query("SELECT token FROM auth").get().token;
  const call=async(method,path,body)=>{const r=await fetch(base+path,{method,headers:{Authorization:`Bearer ${token}`,"Content-Type":"application/json"},body:body?JSON.stringify(body):undefined});return [r.status,await r.json()];};
  for(const intro of (await call("GET","/api/feature-intros"))[1]?.data?.pending??[]) await call("POST",`/api/feature-intros/${intro.id}/answer`,{answer:"off"});
  for(const id of ["old","new"]) db.query("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('claude',?,?,?)").run(id,JSON.stringify({id,label:id==="old"?"Alex":"Alex Nxsys",email:"alex@example.test",status:"active",createdAt:1,profileData:{account:{uuid:"fixture-uuid"},organization:{name:"Fixture org"}}}),seal({accessToken:"sk-ant-oat01-fake-entry-test",refreshToken:""}));
  assert.equal((await call("POST","/api/accounts/missing/usage/refresh",{}))[0],404);
  const accounts=(await call("GET","/api/accounts"))[1].data;
  assert.equal(accounts.find(a=>a.id==="new").sameAccountAs[0].label,"Alex");
  browser=await chromium.launch({executablePath:process.env.CHROME,headless:true});
  for(const [device,width,height] of [["desktop",1440,900],["phone",390,844]]) {
    const context=await browser.newContext({viewport:{width,height}});
    await context.addInitScript(t=>{localStorage.setItem("ppm-auth-token",t);localStorage.setItem("ppm-onboarding-v1",JSON.stringify({version:1,status:"dismissed",familiarity:null,goal:null,currentStep:null,projectName:null,sessionId:null,completed:[],skipped:[]}));},token);
    const page=await context.newPage();
    await page.goto(base+"/?openSettings=accounts");
    // Accounts are table rows (a two-line list on a phone); the details are in the opened row / bottom sheet.
    const card=await openAccount(page,"new");
    assert.match(await card.innerText(),/Usage unknown - fallback under lowest-usage rotation/);
    assert.match(await card.innerText(),/Same Claude account as Alex/);
    assert.match(await card.innerText(),/alex@example.test/);
    const button=card.getByRole("button",{name:"Refresh usage",exact:true});
    assert.equal(Math.round((await button.boundingBox()).height),device==="desktop"?28:26);
    const response=page.waitForResponse(r=>r.url().endsWith("/api/accounts/new/usage/refresh")&&r.request().method()==="POST");
    await button.click();await response;
    await card.locator('[data-testid="usage-read-error"]').waitFor();
    assert.match(await card.innerText(),/Usage unknown - fallback under lowest-usage rotation/);
    await context.close();console.log(device+": per-account refresh, identity, unknown rule PASS");
  }
  console.log("Windows isolated entry-path PASS");
} finally {
  await browser?.close();db?.close();child.kill();
  await new Promise(r=>{if(child.exitCode!==null)r();else child.once("exit",r);});
}
