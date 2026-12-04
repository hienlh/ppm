// Paired contract for `session_set_mode` on `/api/sessions-mcp` (TS 76b70b9d1), called by the PPM Assistant through the
// real Claude CLI scripted by the fake Anthropic API:
//  - off until its switch is on (the `chat-mode-tool-2026-11` feature), and never offered to an ordinary chat;
//  - a lower applies at once with no mode card; the same mode changes nothing; bad input is refused before anything;
//  - a raise waits on a `mode` card in the Assistant's chat: denied, nothing changes; allowed, it applies;
//  - every answer is the tool's JSON, compared step by step with the reference.
import assert from "node:assert/strict";
import {mkdirSync} from "node:fs";
import {runPaired,toolText} from "./p8-assistant-tools-lib.mjs";

const P=process.env.HOME+"/proj-mode";
const sessionCall=(name,input={})=>"TOOL: "+JSON.stringify({name:"mcp__ppm-sessions__"+name,input});

await runPaired("session_set_mode",async kit=>{
  const {call,rec}=kit;
  mkdirSync(P,{recursive:true});
  await call("POST","/api/projects",{path:P,name:"alpha"});
  const target=(await call("POST","/api/project/alpha/chat/sessions",{providerId:"claude",title:"Worker"}))[1].data.id;
  let assistant=await kit.chat();

  // One turn in a chat: every card it shows (a tool's own permission card is allowed; a session tools' card gets
  // `collab`), and every tool result.
  const turnIn=(project,sessionId,line,collab="allow_once")=>new Promise((resolve,reject)=>{
    const ws=new WebSocket("ws://127.0.0.1:"+kit.port+"/ws/project/"+encodeURIComponent(project)+"/chat/"+encodeURIComponent(sessionId)+"?providerId=claude&token="+encodeURIComponent(kit.token));
    const out={cards:[],results:[],done:null};
    let sent=false;
    const timer=setTimeout(()=>{ws.close();reject(Error("turn timed out: "+line));},60000);
    ws.onmessage=async e=>{
      const f=JSON.parse(e.data);
      if(f.type==="session_state"&&!sent){
        sent=true;
        ws.send(JSON.stringify({type:"message",content:line,clientMessageId:crypto.randomUUID()}));
      }
      if(f.type==="approval_request"){
        out.cards.push({tool:f.tool,kind:f.input?.kind??null,input:f.tool==="ppm:session_collab"?f.input:undefined});
        if(f.tool==="ppm:session_collab")await call("POST","/api/sessions-collab/approvals/"+encodeURIComponent(f.requestId),{answer:collab});
        else ws.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved:true}));
      }
      if(f.type==="tool_result")out.results.push(toolText(f.output));
      if(f.type==="done"){out.done=f.resultSubtype??null;clearTimeout(timer);ws.close();resolve(out);}
    };
  });
  const setMode=(input,collab)=>turnIn("__assistant__",assistant,sessionCall("session_set_mode",input),collab);
  const modeCards=out=>out.cards.filter(c=>c.kind==="mode");

  // Off until the switch is on: not offered, so the CLI refuses the call itself.
  rec("off: not offered",await setMode({session_id:target,mode:"plan"}));

  assert.equal((await call("PUT","/api/settings/ai",{ppm_tools:{session_set_mode:true}}))[0],200);
  // A running chat keeps the tools its CLI listed at start (TS); Rust restarts a parked CLI whose options changed
  // (docs/deviations.md, warm Claude CLI). A new Assistant chat lists the tool on both.
  assistant=await kit.chat();

  // An ordinary chat never gets it, switch on or not.
  rec("ordinary chat: not offered",await turnIn("alpha",target,sessionCall("session_set_mode",{session_id:target,mode:"plan"})));

  // Refused before anything changes.
  rec("unknown mode",await setMode({session_id:target,mode:"turbo"}));
  rec("reason not text",await setMode({session_id:target,mode:"plan",reason:5}));
  rec("not a session id",await setMode({session_id:"x",mode:"plan"}));

  // A lower applies at once, with no mode card.
  const lowered=await setMode({session_id:target,mode:"plan",reason:"read only"});
  assert.equal(modeCards(lowered).length,0,"a lower shows no mode card");
  rec("lower Smart -> Plan",lowered);
  rec("the same mode again",await setMode({session_id:target,mode:"PLAN"}));

  // A raise waits on a card in the Assistant's chat.
  const denied=await setMode({session_id:target,mode:"acceptEdits",reason:"needs to edit"},"deny");
  assert.equal(modeCards(denied).length,1,"a raise shows a mode card");
  rec("raise Plan -> Smart, denied",denied);
  const allowed=await setMode({session_id:target,mode:"acceptEdits",reason:"needs to edit"});
  assert.equal(modeCards(allowed).length,1);
  rec("raise Plan -> Smart, allowed",allowed);
  return kit.log;
});
