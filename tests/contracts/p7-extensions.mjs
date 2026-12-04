import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {mkdirSync,readFileSync,writeFileSync,symlinkSync} from "node:fs";

assert.equal(process.env.PPM_RS_HOME,"/scratch/rust");
const token=execFileSync("ppm-server",["token"],{encoding:"utf8",env:{...process.env,PPM_RS_DEV_DOORS:"1"}}).trim();
mkdirSync("/scratch/graph");
writeFileSync("/scratch/graph/test.ts","const point = {alpha: 1};\nconst broken: string = 1;\npoint.\n");
writeFileSync("/scratch/graph/tsconfig.json",'{"compilerOptions":{"strict":true}}');
symlinkSync("/app/node_modules","/scratch/graph/node_modules");
const base="http://127.0.0.1:8303";
const created=await fetch(base+"/api/projects",{method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify({name:"graph",path:"/scratch/graph"})});
assert.equal(created.status,201);
const socket=new WebSocket(base.replace("http:","ws:")+"/ws/extensions?token="+encodeURIComponent(token));
const frames=[];
socket.onmessage=e=>frames.push(JSON.parse(e.data));
await new Promise((resolve,reject)=>{socket.onopen=resolve;socket.onerror=reject;});
const send=msg=>socket.send(JSON.stringify(msg));
async function take(type){
  for(let i=0;i<150;i++){
    const at=frames.findIndex(f=>f.type===type);
    if(at>=0)return frames.splice(at,1)[0];
    await Bun.sleep(50);
  }
  throw Error("No "+type+"; frames "+frames.map(f=>f.type+" "+(f.message??"")).join(", "));
}
try{
  send({type:"ready"});
  await take("client:hello");
  const {contributions,activationErrors}=await take("contributions:update");
  assert.equal(activationErrors,undefined);
  assert(contributions.commands.some(c=>c.command==="git-graph.view"));
  send({type:"command:execute",command:"git-graph.view",args:["/scratch/graph"]});
  const panel=await take("webview:create");
  assert.equal(panel.viewType,"git-graph.view");
  const html=await take("webview:html");assert.equal(html.panelId,panel.panelId);assert(html.html.length>1000);
  send({type:"tree:expand",viewId:"fixture",itemId:"parent"});
  assert.deepEqual((await take("tree:update")).items,[]);
  const pid=Number(readFileSync("/scratch/extension-child.pid","utf8"));
  assert(Number.isInteger(pid)&&pid>1);
  process.kill(pid,"SIGSTOP");
  send({type:"tree:expand",viewId:"fixture",itemId:"interrupted"});
  await Bun.sleep(150);
  process.kill(pid,"SIGKILL");
  assert.match((await take("notification")).message,/host stopped/i);
  send({type:"command:execute",command:"git-graph.view",args:["/scratch/graph"]});
  assert.equal((await take("webview:create")).viewType,"git-graph.view");
  assert.notEqual(Number(readFileSync("/scratch/extension-child.pid","utf8")),pid);
  console.log("PASS pending extension RPC fails on host death and next command reactivates Git Graph");
  console.log("PASS extension WS ready, Git Graph command, rendered panel HTML and tree response");
}finally{socket.close();}

const {chromium}=await import(process.env.PLAYWRIGHT_MODULE);
const browser=await chromium.launch({executablePath:process.env.CHROME,args:["--no-sandbox","--disable-dev-shm-usage"]});
try {
  const page=await browser.newPage({viewport:{width:1440,height:900}});
  await page.goto(base+"/project/graph");
  await page.locator("input[type=password]").fill(token);
  await page.getByRole("button",{name:"Unlock",exact:true}).click();
  await page.getByTitle("Switch project",{exact:true}).first().waitFor();
  await page.keyboard.press("Escape");
  await page.keyboard.press("F1");
  await page.locator("input:visible").last().fill("Git Graph: View Repository",{timeout:5000});
  await page.getByText("Git Graph: View Repository",{exact:true}).last().click({timeout:5000});
  await page.locator('iframe[title*="Git Graph"]').first().waitFor({timeout:10000});
  console.log("PASS browser command palette opens the Git Graph iframe");
  await page.evaluate(()=>localStorage.setItem("ppm-settings",JSON.stringify({...JSON.parse(localStorage.getItem("ppm-settings")||"{}"),lspEnabled:true})));
  const lspFrames = [];
  page.on("websocket", ws => {
    if (new URL(ws.url()).pathname !== "/ws/project/graph/lsp") return;
    ws.on("framereceived", ({payload}) => lspFrames.push(JSON.parse(String(payload))));
  });
  await page.goto(base+"/project/graph/editor/test.ts");
  const editor=page.locator(".monaco-editor:visible").first();
  await editor.locator(".squiggly-error").first().waitFor({timeout:20000});
  const closeTunnel = page.locator("div.fixed").filter({has:page.locator(":scope > .pr-8")}).getByRole("button",{name:"Close",exact:true});
  if (await closeTunnel.isVisible()) await closeTunnel.click();
  await editor.locator(".view-lines").click();
  await page.keyboard.press("Control+End");
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("End");
  await page.keyboard.press("Control+Space");
  await editor.locator(".suggest-widget.visible").getByText("alpha",{exact:true}).first().waitFor({timeout:12000});
  assert(lspFrames.some(f => f.method === "textDocument/publishDiagnostics" &&
    f.params.diagnostics.some(d => d.code === 2322)), "TypeScript diagnostic from the project LSP socket");
  assert(lspFrames.some(f => f.t === "response" &&
    (f.result?.items ?? f.result)?.some?.(item => item.label === "alpha")), "member completion from the project LSP socket");
  console.log("PASS Monaco displays a diagnostic and a TypeScript member completion");
} finally {await browser.close();}
