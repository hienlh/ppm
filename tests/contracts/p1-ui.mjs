// Start on a fresh browser context and submit the scratch token through the login form.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE);
const browser = await chromium.launch({executablePath:process.env.CHROME,headless:true,args:["--no-sandbox","--disable-dev-shm-usage"]});
import { readFileSync, statSync } from "node:fs";
const ownership=process.env.PPM_UI_NEW_CHAT?[]:JSON.parse(readFileSync(process.env.PPM_BOOTSTRAP_ROUTES || new URL("../../ppm-server/src/bootstrap/routes.json",import.meta.url)));
const phase=Number(process.env.PPM_RS_PHASE||1);
const preLogin401=new Set();
const firstLoad401=new Set(["/api/auth/check","/api/settings/theme","/api/settings/themes","/api/settings/ui-prefs"]);
let enteringPassword=false;
const errors=[];
const absentProjects=new Set();
const absentReads=new Set();
const socketErrors=new Set();
const socketPhases=new Map([
 ["/ws/project/{name}/terminal/{id}",3],
 ["/ws/project/{name}/chat/{id}",5],
 ["/ws/extensions",7],
]);
const failures=new Set();
function publicPath(url){return new URL(url).pathname.replace(/[0-9a-f]{8}-[0-9a-f-]{27,}/gi,"{id}") .replace(/(\/providers\/)[^/]+/g,"$1{provider}").replace(/(\/project\/)[^/]+/g,"$1{name}").replace(/(\/projects\/)[^/]+\/image/g,"$1{name}/image");}
if(process.env.PPM_UI_NEW_CHAT){
 try{
   const base="http://127.0.0.1:8303";
   const token=execFileSync("ppm-server",["token"],{encoding:"utf8",env:{...process.env,PPM_RS_DEV_DOORS:"1"}}).trim();
   const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
   assert.equal((await fetch(base+"/api/projects",{method:"POST",headers,body:JSON.stringify({name:"chat-browser",path:"/scratch/project"})})).status,201);
   for(const provider of ["claude","codex"]){
     assert.equal((await fetch(base+"/api/settings/ai",{method:"PUT",headers,body:JSON.stringify({default_provider:provider,new_chat_provider_mode:"default",...(provider==="codex"?{providers:{codex:{type:"cli",cli_command:"codex"}}}:{})})})).status,200);
     const ctx=await browser.newContext({viewport:{width:1440,height:900}});
     const page=await ctx.newPage();
     await page.goto(base+"/project/chat-browser");
     await page.locator('input[type=password]').fill(token);
     await page.getByRole("button",{name:"Unlock",exact:true}).click();
     await page.getByTitle("Switch project",{exact:true}).first().waitFor();
     const closeTour=page.getByRole("button",{name:"Close",exact:true}).first();
     try{await closeTour.click({timeout:2500});}catch(error){if(error.name!=="TimeoutError")throw error;}
     await page.keyboard.press("Escape");await page.keyboard.press("F1");
     const search=page.locator("input:visible").last();
     await search.fill("New AI Chat",{timeout:5000});
     await page.getByText("New AI Chat",{exact:true}).last().click({timeout:5000});
     const text=page.locator("textarea:visible").last();
     await text.fill("browser fixture hello",{timeout:10000});
     await text.press("Enter");
     await page.getByText(provider==="codex"?"loopback Codex fixture":"Reply to: browser fixture hello",{exact:true}).first().waitFor({timeout:20000});
     console.log("PASS New AI Chat click, send and displayed reply",provider);
     await ctx.close();
   }
 }finally{await browser.close();}
}else try{
 const ctx=await browser.newContext({viewport:{width:1440,height:900}});
 const page=await ctx.newPage();
 page.on("console",m=>{if(m.type()!=="error")return;
   const path=publicPath(m.location().url||"http://localhost");
   const socket=m.text().match(/WebSocket connection to ['"](wss?:[^'"]+)/i);
   if(socket){
     const route=publicPath(socket[1]).replace(/(\/terminal\/)[^/]+/,"$1{id}");
     socketErrors.add(route);
     if(socketPhases.get(route)>phase)return;
   }
   const status=m.text().match(/status of (\d+)/)?.[1]||"console error";
   const fileRoute=new URL(m.location().url||"http://localhost").pathname.match(/^\/api\/project\/([^/]+)\/files\/(read|list)$/);
   if(status==="404" && fileRoute && absentProjects.has(decodeURIComponent(fileRoute[1]))){
     absentReads.add(decodeURIComponent(fileRoute[1])+" files/"+fileRoute[2]);
     return;
   }
   if(!enteringPassword && status==="401" && firstLoad401.has(path))preLogin401.add(path);
   else errors.push([path,status]);});
 page.on("pageerror",()=>errors.push(["page","exception"]));
 page.on("response",r=>{if(r.status()>=500)failures.add(r.status()+" "+publicPath(r.url()));});
 const base="http://127.0.0.1:8303";
 await page.goto(base);
 const token=execFileSync("ppm-server",["token"],{encoding:"utf8",env:{...process.env,PPM_RS_DEV_DOORS:"1"}}).trim();
 const registry=await fetch(base+"/api/projects",{headers:{Authorization:"Bearer "+token}});
 assert.equal(registry.status,200);
 for(const project of (await registry.json()).data){
   try {statSync(project.path);} catch(error){
     if(error.code!=="ENOENT")throw error;
     absentProjects.add(project.name);
   }
 }
 await page.locator('input[type=password]').fill(token);
 // Compare an entire unauthenticated first load before submitting the token.
 await page.waitForLoadState("networkidle",{timeout:10000});
 enteringPassword=true;
 await page.getByRole("button",{name:"Unlock",exact:true}).click();
 const switcher=page.getByTitle("Switch project",{exact:true}).first();
 const popup=page.getByRole("button",{name:"Close",exact:true}).first();
 try {await popup.waitFor({timeout:2500}); await popup.click();} catch(e){if(e.name!=="TimeoutError")throw e;}
 await switcher.click({timeout:10000});
 const rows=page.locator("[data-row-index]");
 await rows.first().waitFor();
 assert.equal(await rows.count(),21);
 console.log("PASS project switcher lists 21 imported projects");
 await rows.nth(1).locator("button").first().click();
 await page.waitForURL(u=>u.pathname.startsWith("/project/"),{timeout:10000});
 await page.reload();
 await switcher.waitFor();
 await page.waitForTimeout(1500);
 console.log("PASS login, project open and deep-link reload");
} finally{
 await browser.close();
 console.log("Pre-login 401:",[...preLogin401].sort().join(", "));
 console.log("Verified unmounted project 404s:",[...absentReads].sort().join(", ")||"none");
 console.log("Remaining HTTP 5xx:",[...failures].join(", ")||"none");
 console.log("Failed WebSocket upgrades:",[...socketErrors].join(", "));
 console.log("Console errors:",JSON.stringify([...new Set(errors.map(e=>e.join(" ")))]));
}
function deferred(path) {
 return ownership.some(row=>row.route===path && row.deferred && row.phase>phase);
}
const unexpected=[...failures].filter(f=>!f.startsWith("501 ") || !deferred(f.slice(4)));
assert.deepEqual(unexpected,[],"Unowned or overdue HTTP errors");
assert.deepEqual(errors.filter(([path,status])=>status!=="501" || !deferred(path)),[],"Unexplained console errors");
