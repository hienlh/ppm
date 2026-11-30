// Start on a fresh browser context and submit the scratch token through the login form.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE);
const browser = await chromium.launch({executablePath:process.env.CHROME,headless:true,args:["--no-sandbox","--disable-dev-shm-usage"]});
const errors=[];
const failures=new Set();
function publicPath(url){return new URL(url).pathname.replace(/[0-9a-f]{8}-[0-9a-f-]{27,}/gi,"{id}").replace(/(\/project\/)[^/]+/g,"$1{name}").replace(/(\/projects\/)[^/]+\/image/g,"$1{name}/image");}
try{
 const ctx=await browser.newContext({viewport:{width:1440,height:900}});
 const page=await ctx.newPage();
 page.on("console",m=>{if(m.type()==="error")errors.push([publicPath(m.location().url||"http://localhost"),m.text().match(/status of (\d+)/)?.[1]||"console error"]);});
 page.on("pageerror",()=>errors.push(["page","exception"]));
 page.on("response",r=>{if(r.status()>=500)failures.add(r.status()+" "+publicPath(r.url()));});
 const base="http://127.0.0.1:8291";
 await page.goto(base);
 const token=execFileSync("ppm-server",["token"],{encoding:"utf8"}).trim();
 await page.locator('input[type=password]').fill(token);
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
 console.log("Unexpected HTTP 5xx:",[...failures].join(", ")||"none");
 console.log("Console errors:",JSON.stringify([...new Set(errors.map(e=>e.join(" ")))]));
}
assert.equal(failures.size,0);
assert.equal(errors.length,0);
