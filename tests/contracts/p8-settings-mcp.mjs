// Paired contract for the Assistant's settings_set / settings_undo tools: the real Claude CLI, scripted by the fake
// Anthropic API only, drives the same turns against Rust (8343) and TypeScript (8345), each on its own disposable home.
// Covers the approval card (what it shows, allow, deny, a value that moved while it waited, the turn stopped while it
// waited), Full mode (no card for a direct setting in a turn the user started, a card for a permission-changing one, the
// per-turn cap, switching back to Ask), the refusals that ask nobody, and Undo. A write that happened without a matching
// approval would show as a changed value or a change row the other server does not have. Transcripts are normalised
// (clock values, generated ids) and must be identical, step by step.
import assert from "node:assert/strict";
import {Database} from "bun:sqlite";

const servers=[
  ["rust",Number(process.env.PPM_RS_PORT),process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
  ["ts",Number(process.env.PPM_TS_PORT||Number(process.env.PPM_RS_PORT)+2),process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
];
const norm=value=>JSON.parse(JSON.stringify(value)
  .replace(/"(at|undoneAt)":\d+/g,'"$1":"T"')
  .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g,"UUID"));

// The frame's `output` is the tool's text in Rust and a JSON string of content blocks in the reference: compare the text.
function toolText(output){
  let value=output;
  if(typeof value==="string"&&value.startsWith('[{"type":"text"')){try{value=JSON.parse(value);}catch{}}
  return Array.isArray(value)?value.map(b=>b?.text??"").join(""):typeof value==="string"?value:JSON.stringify(value);
}

async function scenario(label,port,token){
  const log=[];
  const base="http://127.0.0.1:"+port;
  const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  const call=async(method,path,body)=>{
    const response=await fetch(base+path,{method,headers,body:body===undefined?undefined:JSON.stringify(body)});
    let json=null;try{json=await response.json();}catch{}
    return [response.status,json];
  };
  const rec=(name,value)=>{log.push([name,norm(value)]);console.error(label,name,JSON.stringify(value).slice(0,700));};
  const mode=async(permission_mode)=>(await call("PUT","/api/assistant/settings",{permission_mode}))[0];
  const chat=async()=>(await call("POST","/api/project/__assistant__/chat/sessions",{assistant:true,providerId:"claude",title:"Settings tools"}))[1].data.id;
  const changes=async()=>(await call("GET","/api/assistant/settings-changes?limit=500"))[1].data.changes.map(c=>({id:c.id,key:c.key,origin:c.origin,approval:c.approval,before:c.beforeText,after:c.afterText,undone:c.undoneAt?true:false}));

  // One turn: the scripted line, every card shown, what the user did with it, every tool result.
  // `onCard(frame)` answers true / false, or "cancel" to stop the turn instead of answering.
  async function turn(line,onCard=()=>true){
    const id=await chat();
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/__assistant__/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
    const out={cards:[],resolved:[],results:[],done:null};
    Object.defineProperty(out,"chat",{value:id,enumerable:false});
    let sent=false,cancelled=false;
    try{
      await new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>reject(Error("settings tool turn timed out: "+line)),45000);
        ws.onmessage=async e=>{
          const f=JSON.parse(e.data);
          if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content:"ASSISTANT: "+line,permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
          if(f.type==="approval_request"){
            out.cards.push({tool:f.tool,input:f.input,summary:f.summary,origin:f.origin});
            const decision=await onCard(f);
            if(decision==="cancel"){cancelled=true;ws.send(JSON.stringify({type:"cancel"}));}
            else ws.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved:decision}));
          }
          if(f.type==="approval_resolved")out.resolved.push(f.approved);
          if(f.type==="tool_result")out.results.push(toolText(f.output));
          if(f.type==="done"){out.done=f.resultSubtype??null;clearTimeout(timer);resolve();}
          // A stopped turn ends with the chat going idle, not with a `done`.
          if(cancelled&&f.type==="phase_changed"&&f.phase==="idle"){out.done="stopped";clearTimeout(timer);resolve();}
        };
      });
    }finally{ws.close();}
    return out;
  }
  const device=async()=>{
    const out=await turn('get {"keys":["device_name"]}');
    assert.ok(out.results[0],"settings_get answered nothing: "+JSON.stringify(out));
    return JSON.parse(out.results[0]).settings[0].shown;
  };
  const set=(key,value)=>`set ${JSON.stringify({changes:[{key,value}]})}`;

  assert.equal((await call("PUT","/api/assistant/settings",{settings_tools:true}))[0],200);
  assert.equal(await mode("ask"),200);
  rec("tools listed with the tools on",(await turn('get {"keys":["device_name"]}')).results);
  // The areas changed only elsewhere, `web-browser` among them since TS d9655127.
  rec("get: the areas, and those changed elsewhere",(await turn('get {}')).results);
  rec("get: the web-browser area",(await turn('get {"area":"web-browser"}')).results);

  // Ask mode: every change shows a card, and only an Allow writes.
  rec("ask: allow",await turn(set("device_name","Probe A")));
  rec("ask: after allow",[await device(),await changes()]);
  rec("ask: deny",await turn(set("device_name","Probe B"),()=>false));
  rec("ask: after deny",[await device(),await changes()]);
  rec("ask: moved while the card waited",await turn(set("device_name","Probe C"),async()=>{
    await call("PUT","/api/settings/device-name",{device_name:"Outside"});
    return true;
  }));
  rec("ask: after moved",[await device(),await changes()]);
  const stopped=await turn(set("device_name","Probe D"),()=>"cancel");
  // How a stopped turn announces its end (a `done` frame or the chat going idle) is the Stop contract's business.
  rec("ask: stopped while the card waited",{...stopped,done:undefined});
  rec("ask: after stopped",[await device(),await changes()]);
  rec("ask: the card is gone once the turn ended",await new Promise(resolve=>{
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/__assistant__/chat/"+stopped.chat+"?providerId=claude&token="+encodeURIComponent(token));
    ws.onmessage=e=>{const f=JSON.parse(e.data);if(f.type==="session_state"){ws.close();resolve({pendingApproval:f.pendingApproval,phase:f.phase});}};
  }));

  // Refusals and no-ops ask nobody and write nothing.
  for(const [name,line] of [
    ["unchanged",set("device_name","Outside")],
    ["unknown key",set("nope.nothing",1)],
    ["secret",set("auth.token","x")],
    ["wrong type",set("log_level","loud")],
    ["twice",`set ${JSON.stringify({changes:[{key:"device_name",value:"a"},{key:"device_name",value:"b"}]})}`],
    ["empty",`set ${JSON.stringify({changes:[]})}`],
    ["public link goes through its own tool",set("tunnel.enabled",true)],
  ])rec("ask: refused, "+name,await turn(line));
  rec("ask: after refusals",[await device(),await changes()]);

  // Undo: the card names the value it puts back; a change that moved since is left alone.
  const made=await turn(set("device_name","Undoable"));
  rec("ask: a change to undo",made);
  const undoId=(await changes()).at(-1).id;
  rec("undo: allow",await turn("undo "+undoId));
  rec("undo: after allow",[await device(),await changes()]);
  rec("undo: again",await turn("undo "+undoId));
  rec("undo: missing",await turn("undo 9999"));
  rec("undo: moved since",await turn("undo 1"));
  rec("undo: deny",await turn("undo "+((await changes()).filter(c=>!c.undone)[0]?.id??1),()=>false));
  rec("undo: after deny",[await device(),await changes()]);

  // Full mode: a direct setting in a turn the user started needs no card; one that changes permissions or silences
  // an alert still does; ten actions a turn, then the next one asks.
  assert.equal(await mode("full"),200);
  rec("full: direct setting, no card",await turn(set("device_name","Probe F")));
  rec("full: after direct",[await device(),await changes()]);
  rec("full: card-tier setting still asks",await turn(set("notifications.events.approval_request",false)));
  rec("full: card-tier denied",await turn(set("notifications.events.approval_request",true),()=>false));
  rec("full: after card-tier",await changes());
  const twelve=await turn("sets 12");
  rec("full: the eleventh action of a turn asks",{cards:twelve.cards.length,results:twelve.results.map(r=>JSON.parse(r).approval),done:twelve.done});
  rec("full: the count starts again next turn",await turn(set("device_name","Probe G")));
  rec("full: after the cap",await changes());
  // The switch is read per call: back to Ask, the same change shows a card.
  assert.equal(await mode("ask"),200);
  rec("ask again: card",await turn(set("device_name","Probe H")));
  rec("ask again: after",await changes());

  // The query log's limits (PUT /api/settings/query-audit) and the account rotation strategy (PUT /api/accounts/settings).
  const keys=['query_audit.retention_days','query_audit.max_size_mb','accounts.strategy'];
  const audit=async()=>[await call("GET","/api/settings/query-audit"),await call("GET","/api/accounts/settings")].map(([status,body])=>[status,body?.data&&{...body.data,size_bytes:undefined}]);
  rec("panes: read the new keys",(await turn(`get ${JSON.stringify({keys})}`)).results);
  rec("panes: the routes before",await audit());
  rec("panes: raise the log's days",await turn(set("query_audit.retention_days",60)));
  rec("panes: lower the log's size",await turn(set("query_audit.max_size_mb",20)));
  rec("panes: lower the log's days, denied",await turn(set("query_audit.retention_days",7),()=>false));
  rec("panes: below the log's size minimum",await turn(set("query_audit.max_size_mb",9)));
  rec("panes: above the log's days maximum",await turn(set("query_audit.retention_days",3651)));
  rec("panes: not a whole number",await turn(set("query_audit.retention_days",1.5)));
  rec("panes: unchanged",await turn(set("query_audit.retention_days",60)));
  rec("panes: strategy",await turn(set("accounts.strategy","fill-first")));
  rec("panes: strategy denied",await turn(set("accounts.strategy","lowest-usage"),()=>false));
  rec("panes: strategy unknown",await turn(set("accounts.strategy","random")));
  rec("panes: read after",(await turn(`get ${JSON.stringify({keys})}`)).results);
  rec("panes: the routes after",await audit());
  rec("panes: changes",await changes());
  const lastId=(await changes()).at(-1).id;
  rec("panes: undo the strategy",await turn("undo "+lastId));
  rec("panes: after undo",[await audit(),await changes()]);

  // Off: the tools are not offered to a chat that starts now.
  assert.equal((await call("PUT","/api/assistant/settings",{settings_tools:false}))[0],200);
  rec("tools off: a call has no tool",await turn(set("device_name","Probe I")));
  rec("tools off: nothing written",await changes());
  return log;
}

const logs=[];
for(const [label,port,home,file,query] of servers){
  assert.ok(home&&home.startsWith("/scratch/"),"scratch home required");
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(query).get();
  db.close();
  const log=await scenario(label,port,token);
  console.log("RAN settings MCP scenario",label,port,log.length,"steps");
  logs.push([label,log]);
}
const [[,rust],[,ts]]=logs;
assert.equal(rust.length,ts.length);
let different=0;
for(let i=0;i<rust.length;i++){
  try{assert.deepEqual(rust[i],ts[i]);}
  catch{different++;console.error("DIFFERENT step",i,rust[i][0]);console.error("rust",JSON.stringify(rust[i][1]));console.error("ts  ",JSON.stringify(ts[i][1]));}
}
assert.equal(different,0,different+" steps differ");
console.log("PASS settings_set and settings_undo approvals, Full mode and stale checks match the reference");
