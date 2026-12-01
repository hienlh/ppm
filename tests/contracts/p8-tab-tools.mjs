// Paired contract for the AI's tab tools on /api/tab-tools-mcp (open_file, open_preview) against the pinned TypeScript, through
// the real Claude CLI scripted by the fake Anthropic API (`TABTOOL: [[name,input],…]`). An ordinary project chat is given the
// ppm-tabs server with its capability token; the sending socket plays the user's device and answers every `tab_open` request.
//  - target proof: a file in the project, a line, a missing file, a folder, a path outside the project, a credential file,
//    malformed input — all answered with the reference's own text before any device is asked;
//  - the device's side: opened, refused with a reason, answered with fields PPM must drop;
//  - no device: a chat whose only socket is no screen (`?viewer=0`) gets the "no device" answer at once;
//  - session scope: a second chat has its own token and its own device; a deleted chat's token no longer works (the token
//    itself is not obtainable over HTTP, so that half is the unit tests' — here the deleted chat's calls are not asked of
//    the first chat's device).
import assert from "node:assert/strict";
import {mkdirSync,writeFileSync} from "node:fs";
import {Database} from "bun:sqlite";
import {runPaired,toolText} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const root=H+"/tabtools";

await runPaired("AI tab tools",async kit=>{
  const {call,rec,label,port}=kit;
  const home=label==="rust"?process.env.PPM_RS_HOME:process.env.PPM_HOME;
  const db=new Database(home+"/"+(label==="rust"?"ppm-rs.db":"ppm.db"),{readonly:true});
  const {token}=db.query(label==="rust"?"SELECT token FROM auth":"SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'").get();
  db.close();

  mkdirSync(root+"/app/src",{recursive:true});mkdirSync(root+"/app/docs",{recursive:true});
  writeFileSync(root+"/app/src/a.txt","one\ntwo\nthree\n");
  writeFileSync(root+"/app/docs/page.html","<html><body>hi</body></html>");
  writeFileSync(root+"/app/docs/notes.md","# notes\n");
  mkdirSync(H+"/.cloudflared",{recursive:true});writeFileSync(H+"/.cloudflared/cert.pem","x");
  assert.equal((await call("POST","/api/projects",{path:root+"/app",name:"app"}))[0],201);

  // open_file and open_preview are offered only when the user switched them on (Settings → Tools).
  assert.equal((await call("PUT","/api/settings/ai",{ppm_tools:{open_file:true,open_preview:true}}))[0],200);

  const session=async()=>(await call("POST","/api/project/app/chat/sessions",{providerId:"claude",title:"Tab tools"}))[1].data.id;

  // One turn: `items` are [tool, input]; every `tab_open` the server sends is answered by `answer(frame)` on the sending socket.
  async function turn(chatId,items,answer,query=""){
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/app/chat/"+chatId+"?providerId=claude&token="+encodeURIComponent(token)+query);
    const out={asked:[],results:[],cards:[]};
    let sent=false;
    try{
      await new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>reject(Error("tab tools turn timed out")),90000);
        ws.onmessage=e=>{
          const f=JSON.parse(e.data);
          if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content:"TABTOOL: "+JSON.stringify(items),permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
          if(f.type==="tab_open"){
            const {type,requestId,...request}=f;
            out.asked.push(request);
            const a=answer?answer(request):{opened:true};
            ws.send(JSON.stringify({type:"tab_open_result",requestId,...a}));
          }
          if(f.type==="approval_request")out.cards.push(f.tool);
          if(f.type==="tool_result")out.results.push(toolText(f.output));
          if(f.type==="done"){clearTimeout(timer);resolve();}
        };
      });
    }finally{ws.close();}
    return out;
  }
  const run=async(name,chatId,items,answer,query)=>{
    const out=await turn(chatId,items,answer,query);
    assert.deepEqual(out.cards,[],name+": a card was shown");
    assert.equal(out.results.length,items.length,name+": every call answers: "+JSON.stringify(out.results));
    assert.ok(!out.results.some(r=>r.includes("No such tool available")),name+": the tool was not offered: "+JSON.stringify(out.results));
    rec(name,{calls:items.map(([tool,input],i)=>[tool,input,out.results[i]]),asked:out.asked});
  };

  const chat=await session();
  await run("open_file",chat,[["open_file",{path:"src/a.txt"}],["open_file",{path:"src/a.txt",line:2}],["open_file",{path:root+"/app/src/a.txt",line:1}],["open_file",{path:"docs/notes.md"}]]);
  await run("open_file refused before any device is asked",chat,[["open_file",{path:"nope.txt"}],["open_file",{path:"src"}],["open_file",{path:"/etc/hostname"}],["open_file",{path:"~/.cloudflared/cert.pem"}],["open_file",{path:"../outside.txt"}],["open_file",{}],["open_file",{path:""}]]);
  await run("open_preview",chat,[["open_preview",{path:"docs/page.html"}],["open_preview",{path:"docs/notes.md"}],["open_preview",{path:"nope.html"}],["open_preview",{path:"/etc/hostname"}]]);
  await run("the device refuses",chat,[["open_file",{path:"src/a.txt"}],["open_preview",{path:"docs/page.html"}]],()=>({opened:false,error:"no such panel"}));
  await run("the device answers oddly",chat,[["open_file",{path:"src/a.txt"}],["open_file",{path:"src/a.txt",line:3}]],(()=>{let n=0;return()=>[{opened:true,shownProject:"other",junk:1},{opened:false,error:"x".repeat(600)}][n++];})());

  // Session scope: each chat is asked of its own sending socket, so a second chat's turn never reaches the first chat's device.
  const second=await session();
  await run("a second chat",second,[["open_file",{path:"src/a.txt"}]]);

  // A chat whose only socket is no screen has no device to ask.
  const headless=await session();
  await run("no device",headless,[["open_file",{path:"src/a.txt"}],["open_preview",{path:"docs/page.html"}]],undefined,"&viewer=0");

  // A deleted chat's calls stop: nothing of the endpoint answers for it, and the other chats are unaffected.
  assert.equal((await call("DELETE","/api/project/app/chat/sessions/"+second))[0],200);
  await run("after another chat was deleted",chat,[["open_file",{path:"src/a.txt"}]]);

  // Codex: the server is registered on the thread's own config with a bearer token in the child's environment, the tools are used
  // (the device answers over the sending socket) while the new chat is renamed to its thread id, and the token goes with the chat.
  const codexTurn=async(chatId,content,answer)=>{
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/app/chat/"+chatId+"?providerId=codex&token="+encodeURIComponent(token));
    const out={asked:[],text:"",migrated:null};
    let sent=false;
    try{
      await new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>reject(Error("codex tab tools turn timed out")),60000);
        ws.onmessage=e=>{
          const f=JSON.parse(e.data);
          if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content,permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
          if(f.type==="session_migrated")out.migrated=f.newSessionId;
          if(f.type==="tab_open"){
            const {type,requestId,...request}=f;
            out.asked.push(request);
            ws.send(JSON.stringify({type:"tab_open_result",requestId,...answer(request)}));
          }
          if(f.type==="text")out.text+=f.content;
          if(f.type==="approval_request"){clearTimeout(timer);reject(Error("a card was shown: "+f.tool));}
          if(f.type==="done"){clearTimeout(timer);resolve();}
        };
      });
    }finally{ws.close();}
    return out;
  };
  const mcp=(tok,body,headers={})=>fetch("http://127.0.0.1:"+port+"/api/tab-tools-mcp",{method:"POST",headers:{"Content-Type":"application/json",...(tok?{Authorization:"Bearer "+tok}:{}),...headers},body:JSON.stringify(body)}).then(async r=>[r.status,await r.text()]);
  const codexChat=(await call("POST","/api/project/app/chat/sessions",{providerId:"codex",title:"Codex tabs"}))[1].data.id;
  const first=await codexTurn(codexChat,"tab tools fixture",()=>({opened:true}));
  assert.ok(first.migrated,"a new Codex chat is renamed to its thread during the first turn");
  // Only the tools ppm-rs serves so far are compared (the rest land with their own slices and this list widens with them).
  const SERVED=["open_file","open_preview"];
  const only=r=>({...r,listed:r.listed.filter(n=>SERVED.includes(n))});
  const reported=only(JSON.parse(first.text));
  rec("codex: registration, listing and calls across the rename",{reported,asked:first.asked,renamed:first.migrated!==codexChat});
  assert.equal(reported.calls.length,3,first.text);
  // The second turn runs on the renamed chat: a fresh child, the same chat, the same project.
  const {readFileSync}=await import("node:fs");
  const secret1=readFileSync("/scratch/tab-token-"+port,"utf8");
  const again=await codexTurn(first.migrated,"tab tools fixture",()=>({opened:true}));
  rec("codex: second turn after the rename",{reported:only(JSON.parse(again.text)),asked:again.asked});
  // The chat's token works until the chat goes; then it, and the one a second turn was given, are refused.
  const secret=readFileSync("/scratch/tab-token-"+port,"utf8");
  const list={jsonrpc:"2.0",id:1,method:"tools/list"};
  const live=await mcp(secret,list);
  rec("codex: the token before the chat is deleted",{status:live[0],tools:JSON.parse(live[1]).result.tools.map(t=>t.name).filter(n=>SERVED.includes(n))});
  rec("codex: a browser origin, no token, a wrong token",[await mcp(secret,list,{Origin:"http://example.test"}),await mcp("",list),await mcp(secret+"x",list)]);
  assert.equal((await call("DELETE","/api/project/app/chat/sessions/"+first.migrated))[0],200);
  // The pinned build revokes the token under the id the chat was deleted by (the thread id), but Codex minted it under the id the
  // chat started with, so it keeps answering. ppm-rs revokes it (docs/deviations.md, "a Codex chat's tab-tools token"): the step
  // records only that one token served both turns, and the rust side asserts the refusal itself.
  const after=[(await mcp(secret,list))[0],(await mcp(secret1,list))[0]];
  if(label==="rust")assert.deepEqual(after,[401,401]);
  rec("codex: the token after the chat is deleted",{same:secret===secret1});
  return kit.log;
});
