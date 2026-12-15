// Windows scratch-server E2E for ppm/306. No OS input, live data, or live APIs.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), alpha = join(out, "alpha");
for (const d of [home, rsHome, bin, alpha]) mkdirSync(d, { recursive: true });
writeFileSync(join(alpha, "README.md"), "# Alpha\n");
const executable = join(bin, process.platform === "win32" ? "ppm-server.exe" : "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), process.platform === "win32" ? "junction" : "dir");

const fixturePath = new URL('./fixtures/bash-script-anthropic-api.ts', import.meta.url).href;
const fake = spawn('bun', ['-e', `const {startBashScriptApi}=await import(${JSON.stringify(fixturePath)}); console.log(startBashScriptApi().url);`], { windowsHide: true, stdio:['ignore','pipe','inherit'], env: { ...process.env, HOME:home, PPM_HOME:rsHome, PPM_RS_HOME:rsHome } });
process.on('exit',()=>{ try { fake.kill(); } catch {} });
const fakeUrl = await new Promise((resolve,reject)=>{ let text=''; fake.stdout.on('data',b=>{ text+=b; if(text.includes('\n')) resolve(text.trim()); }); fake.on('exit',()=>reject(Error('fake API exited'))); });
const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin" };
if (process.platform === "win32") Object.assign(env, { SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: process.env.PATH, TEMP: home, TMP: home, USERPROFILE: home });
const cli = process.env.CLAUDE_CLI;
if (cli) Object.assign(env, { PPM_RS_CLAUDE_CLI: cli, ANTHROPIC_BASE_URL: fakeUrl, ANTHROPIC_API_KEY: "fixture-only-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" });
const server = spawn(executable, [], { cwd: out, env, windowsHide: true, stdio: ["ignore", "ignore", "ignore"] });
console.log(`Scratch server PID: ${server.pid}`);
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
let browser;
try {
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const db = join(rsHome, "ppm-rs.db");
const sql = (q) => {
  const connection = new DatabaseSync(db);
  try {
    connection.exec("PRAGMA busy_timeout=5000");
    return /^SELECT/i.test(q) ? Object.values(connection.prepare(q).get())[0] : connection.exec(q);
  } finally { connection.close(); }
};
const token = sql("SELECT token FROM auth");
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
assert.equal((await call("POST", "/api/projects", { path: alpha, name: "alpha" }))[0], 201);
assert.equal((await call('PUT','/api/settings/theme',{style:'aurora',mode:'dark'}))[0],200);
const beta = join(out, "beta");
mkdirSync(beta, { recursive: true });
assert.equal((await call("POST", "/api/projects", { path: beta, name: "beta" }))[0], 201);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}


const [, created] = await call("POST", "/api/project/alpha/chat/sessions", {providerId:"claude",title:"Fixture manager"});
const manager = created.data.id;
assert.ok((await call("PUT", "/api/assistant/managers/alpha", {sessionId:manager}))[0] < 300);
const esc = s => s.replaceAll("'", "''");
const ids = Array.from({length:4},(_,i)=>`00000000-0000-4000-8000-${String(i+1).padStart(12,'0')}`);
function seed() {
 sql('DELETE FROM assistant_cards');
 const rows=[['needs_decision','Merge ppm/298?',alpha,{options:[{id:'merge',label:'Merge now'},{id:'hold',label:'Hold'}],rev:1}],['needs_decision','Install 4c463d047?',alpha,{}],['done','Sidebar review complete',alpha,{}],['failed','Preview check needs a retry',beta,{}]];
 rows.forEach(([kind,title,project,payload],i)=>sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${ids[i]}','${kind}','${esc(project)}','${manager}','${title}','Fictional scratch content for this test.','${esc(JSON.stringify(payload))}','open',${Date.now()-10000+i},${Date.now()-10000+i})`));
}
const waitFor = async (what, fn, ms=45000) => {
 for (const until=Date.now()+ms; Date.now()<until;) { if(await fn()) return; await new Promise(r=>setTimeout(r,200)); }
 assert.fail('Timed out: '+what);
};
browser = await chromium.launch({executablePath:need('CHROME'),headless:true});
const errors=[];
for (const theme of ['dark','light']) for (const [device,width,height] of [['desktop',1440,900],['phone',390,844]]) {
 const name=device+'-'+theme;
 await call('PUT','/api/settings/theme',{style:'aurora',mode:theme});
 seed();
 const ctx=await browser.newContext({viewport:{width,height},serviceWorkers:'block'});
 await ctx.addInitScript(({t,theme})=>{
  localStorage.setItem('ppm-auth-token',t);
  localStorage.setItem('ppm-settings',JSON.stringify({themeStyle:'aurora',themeMode:theme}));
  localStorage.setItem('ppm-onboarding-v1',JSON.stringify({version:1,status:'dismissed',completed:[],skipped:[]}));
 },{t:token,theme});
 const pg=await ctx.newPage(); pg.on('pageerror',e=>errors.push(String(e)));
 await pg.goto(base+'/waiting');
 const win=pg.locator('[data-waiting-window]:visible');
 await win.waitFor({timeout:45000});
 const windowBox=await win.boundingBox();
 assert.ok(windowBox.x>=0 && windowBox.x+windowBox.width<=width,'Waiting stays inside the viewport');
 await waitFor('four list items',async()=>await win.locator('[data-waiting-item]').count()===4);
 await waitFor('requested theme',async()=>await pg.locator('html').evaluate((e,t)=>e.classList.contains('dark')===(t==='dark'),theme));
 // This minimal scratch install has no extension host; dismiss its unrelated startup toast.
 await pg.waitForTimeout(1500);
 for(const close of await pg.locator('[data-sonner-toast] [data-close-button]').all()) await close.click();
 await pg.waitForTimeout(500);
 assert.equal(await win.locator('header [data-waiting-decisions]').innerText(),'2');
 assert.equal(await win.locator('header [data-waiting-reports]').innerText(),'2');
 await pg.screenshot({path:join(out,name+'-list.png')});
 const project=win.getByRole('navigation',{name:'Project filters'}).getByRole('button',{name:/alpha/});
 await project.click();
 assert.equal(await win.locator('[data-waiting-item]').count(),3);
 assert.equal(await project.evaluate(e=>e.getBoundingClientRect().height),width<768?26:28);
 await pg.screenshot({path:join(out,name+'-filtered.png')});
 await project.click();
 await win.locator(`[data-waiting-item="${ids[0]}"]`).click();
 const detail=win.locator('[data-waiting-detail]');
 await detail.locator('[data-question-option="0"]').waitFor();
 const primary=detail.getByRole('button',{name:'Send answer',exact:true});
 const primaryBox=await primary.boundingBox();
 assert.equal(primaryBox.height,width<768?26:28);
 if(width<768) assert.equal(await detail.getByTitle('Open manager chat').evaluate(e=>e.getBoundingClientRect().height),22);
 assert.ok(await detail.locator('[data-question-other]').count(),'existing Other composer is present');
 if(width<768) assert.ok(primaryBox.y>height/2 && primaryBox.y+primaryBox.height<=height,'phone footer stays in the thumb zone');
 await pg.screenshot({path:join(out,name+'-card.png')});
 const chosen=pg.waitForResponse(r=>r.url().includes('/choose')&&r.request().method()==='POST');
 await detail.locator('[data-question-option="0"]').click();
 await primary.click();
 assert.equal((await chosen).status(),200);
 await waitFor('answer advances',async()=>await win.locator('[data-waiting-detail]').getAttribute('data-waiting-detail')===ids[1]);
 if(width<768) await win.getByRole('button',{name:'Back',exact:true}).click();
 await win.getByRole('navigation',{name:'Kind filters'}).getByRole('button',{name:/^Unread reports/}).click();
 assert.equal(await win.locator('[data-waiting-item]').count(),2);
 await win.locator(`[data-waiting-item="${ids[2]}"]`).click();
 await pg.screenshot({path:join(out,name+'-report.png')});
 await detail.getByRole('button',{name:'OK (read)',exact:true}).click();
 await waitFor('one report remains',async()=>await win.locator('[data-waiting-item]').count()===1);
 await pg.getByRole('button',{name:'Undo',exact:true}).last().click();
 await waitFor('single Undo restores report',async()=>await win.locator('[data-waiting-item]').count()===2);
 if(width<768) await win.getByRole('button',{name:'Back',exact:true}).click();
 await win.locator(`[data-waiting-item="${ids[2]}"]`).click();
 await detail.getByRole('button',{name:'Reply',exact:true}).click();
 await detail.getByRole('textbox').fill('  Please check the preview again.  ');
 await pg.screenshot({path:join(out,name+'-report-reply.png')});
 const replied=pg.waitForResponse(r=>r.url().includes('/reply')&&r.request().method()==='POST');
 await detail.getByRole('button',{name:'Send reply',exact:true}).click();
 const response=await replied;
 assert.equal(response.status(),200);
 assert.equal(response.request().postDataJSON().text,'  Please check the preview again.  ');
 await waitFor('reply reads report',async()=>await win.locator('[data-waiting-item]').count()===1);
 if(width<768) await win.getByRole('button',{name:'Back',exact:true}).click();
 await win.getByRole('button',{name:'Dismiss all reports',exact:true}).click();
 await waitFor('empty reports',async()=>await win.locator('[data-waiting-item]').count()===0);
 await pg.screenshot({path:join(out,name+'-empty.png')});
 await pg.getByRole('button',{name:'Undo',exact:true}).last().click();
 await waitFor('bulk Undo restores reports',async()=>await win.locator('[data-waiting-item]').count()===1);
 // Full set for visual comparison with the approved seven-row design.
 seed();
 for (const [i,kind,title] of [[5,'urgent','Review the release before handoff'],[6,'question','Which preview should we use?'],[7,'rules_change','Keep release notes concise?']]) {
   sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('visual-${i}','${kind}','${esc(alpha)}','${manager}','${title}','Fictional review content.','{}','open',${Date.now()-i*3600000},${Date.now()})`);
 }
 sql(`UPDATE assistant_cards SET kind='approval' WHERE id='${ids[1]}'`);
 await pg.goto(base+'/waiting');
 await waitFor('seven visual rows',async()=>await pg.locator('[data-waiting-window]:visible [data-waiting-item]').count()===7);
 await pg.waitForTimeout(1500);
 for(const close of await pg.locator('[data-sonner-toast] [data-close-button]').all()) await close.click();
 await pg.waitForTimeout(400);
 await pg.locator('[data-waiting-window]:visible').screenshot({path:join(out,name+'-compact-inbox.png')});
 await pg.goto(base+'/project/alpha/assistant');
 const miu=pg.locator('[data-assistant-body]:visible').first();
 await miu.waitFor({timeout:45000});
 const launcher=miu.locator('[data-waiting-chip]:visible');
 await launcher.waitFor({timeout:45000});
 assert.equal(await miu.locator('[data-decision-card], [data-assistant-card][data-card-status="open"]').count(),0,'Miu has no embedded waiting cards');
 assert.equal(await launcher.evaluate(e=>getComputedStyle(e).whiteSpace),'nowrap');
 assert.equal(await launcher.evaluate(e=>e.getBoundingClientRect().height),width<768?26:28);
 assert.equal(await miu.locator('[data-context-divider]').count(),0,'Miu hides context usage');
 await pg.waitForTimeout(1500);
 for(const close of await pg.locator('[data-sonner-toast] [data-close-button]').all()) await close.click();
 await pg.waitForTimeout(400);
 await pg.screenshot({path:join(out,name+'-miu.png')});
 await launcher.click();
 await pg.locator('[data-waiting-window]:visible').waitFor();
 await ctx.close();
}
assert.deepEqual(errors,[]);
console.log('PASS waiting-window: desktop + phone dark/light, filter, shared decision UI, answer/advance, report read/undo/reply verbatim, bulk read/undo, empty');
} finally {
 if (browser) await browser.close();
 try { server.kill(); } catch {}
 try { fake.kill(); } catch {}
}
