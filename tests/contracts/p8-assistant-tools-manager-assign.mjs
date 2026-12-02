// Paired contract for a recorded deviation (docs/deviations.md → "Manager chat assigned while its CLI runs"): a project chat
// that is made the project's manager after its first turn, while the reference still keeps that turn's CLI subprocess warm.
//  - TypeScript fixes a chat's tool list when its subprocess starts, so the live subprocess has no `report_to_assistant` and
//    the call fails with the CLI's "No such tool available" until something restarts it; no card is raised.
//  - Rust starts a CLI per turn, so the very next turn has the tool and the report becomes a card.
// Each side is checked against its own expectation; the shared log records only that it held, and what both agree on
// (the first turn, and that the chat is the project's manager).
import assert from "node:assert/strict";
import {mkdirSync} from "node:fs";
import {runPaired} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const EXPECTED={ts:"missing",rust:"present"};

await runPaired("Assistant manager assigned while its CLI runs",async kit=>{
  const {call,rec,label,port,token}=kit;
  const root=H+"/assign-"+label;
  mkdirSync(root+"/site",{recursive:true});
  assert.equal((await call("POST","/api/projects",{path:root+"/site",name:"site"}))[0],201);
  // The session tools are an introduced feature: off until the user turns them on.
  assert.equal((await call("PUT","/api/settings/ai",{ppm_tools:{session_status:true,send_to_session:true,create_session:true}}))[0],200);

  // One turn of a project's chat, typed by the user, to its end; the tool results it showed.
  const runChat=(project,id,content)=>new Promise((resolve,reject)=>{
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/"+project+"/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
    const timer=setTimeout(()=>{ws.close();reject(Error("chat run timed out"));},60000);
    const results=[];let sent=false;
    ws.onmessage=e=>{
      const f=JSON.parse(e.data);
      if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content,permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
      if(f.type==="approval_request")ws.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved:true}));
      if(f.type==="tool_result")results.push(typeof f.output==="string"?f.output:JSON.stringify(f.output));
      if(f.type==="done"){clearTimeout(timer);ws.close();resolve({done:f.resultSubtype??null,results});}
    };
  });
  const cards=async()=>{
    const data=(await call("GET","/api/assistant/cards?project=site"))[1]?.data;
    return (Array.isArray(data)?data:data?.cards??[]).map(c=>({kind:c.kind,title:c.title}));
  };

  // A first turn starts the chat's CLI; only then is the chat made the project's manager.
  const chat=(await call("POST","/api/project/site/chat/sessions",{providerId:"claude",title:"Site chat"}))[1].data.id;
  rec("first run",(await runChat("site",chat,"hello")).done);
  assert.equal((await call("PUT","/api/assistant/managers/site",{sessionId:chat}))[0],200);
  const managers=(await call("GET","/api/assistant/managers"))[1]?.data;
  rec("assigned",(managers?.managers??[]).filter(m=>JSON.stringify(m).includes(chat)).length);

  // The next turn reports: the reference's live CLI was listed its tools before the chat was a manager.
  const reported=await runChat("site",chat,"VAULTTOOL: "+JSON.stringify({name:"report_to_assistant",input:{kind:"done",title:"Build finished",body:"All checks are green."}}));
  const after=await cards();
  const outcome=reported.results.some(r=>r.includes("No such tool available"))&&after.length===0?"missing"
    :after.some(c=>c.kind==="done"&&c.title==="Build finished")?"present"
    :"unexpected "+JSON.stringify({results:reported.results,cards:after});
  assert.equal(outcome,EXPECTED[label],label+": report_to_assistant on a chat made manager while its CLI runs");
  rec("report on the live CLI: as this side's deviation row says",{done:reported.done,asExpected:outcome===EXPECTED[label]});
  return kit.log;
},{scrub:(text,label)=>text.replaceAll("assign-"+label,"assign-SIDE")});
