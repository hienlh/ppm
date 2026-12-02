// Shared by the paired Assistant tool-family contracts (p8-assistant-tools-*): the real Claude CLI, scripted by the fake
// Anthropic API only, drives the same turns against Rust (8343) and TypeScript (8345), each on its own disposable data
// folder (the home folder is shared and disposable). A scenario returns a log of named steps; the two logs must be identical
// once clock values, generated ids and each server's own data folder are normalised.
import assert from "node:assert/strict";
import {Database} from "bun:sqlite";

export const servers=[
  ["rust",Number(process.env.PPM_RS_PORT),process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
  ["ts",Number(process.env.PPM_TS_PORT||Number(process.env.PPM_RS_PORT)+2),process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
];

// The frame's `output` is the tool's text in Rust and a JSON string of content blocks in the reference: compare the text.
export function toolText(output){
  let value=output;
  if(typeof value==="string"&&value.startsWith('[{"type":"text"')){try{value=JSON.parse(value);}catch{}}
  const text=Array.isArray(value)?value.map(b=>b?.text??"").join(""):typeof value==="string"?value:JSON.stringify(value);
  // The CLI appends the tool's input schema to an error when the schema was not in the prompt (deferred tools).
  return text.split("\n\nThis tool's input schema was not in your prompt")[0];
}

export function makeKit(label,port,token,ppmDir,extraNorm=v=>v,scrub=s=>s){
  const log=[];
  const base="http://127.0.0.1:"+port;
  const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  const norm=value=>extraNorm(JSON.parse(scrub(JSON.stringify(value))
    .replaceAll(ppmDir,"<PPMDIR>")
    .replace(/"(at|undoneAt|createdAt|updatedAt|lastRunAt|nextFireAt|next_fire_at|last_run_at|created_at|updated_at)":\d+/g,'"$1":"T"')
    .replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z/g,"ISO")
    // A stored wall-clock time (to the second), and one zone under two names: ICU calls Vietnam's zone Asia/Saigon.
    .replace(/\d{4}-\d\d-\d\d \d\d:\d\d:\d\d/g,"WALL")
    .replaceAll("Asia/Saigon","Asia/Ho_Chi_Minh")
    // The wording of a cron parser's complaint is the parser's own (croner in the reference, the cron crate here).
    .replace(/(`cron` is not a valid cron expression: )[^"]*/g,"$1<parser message>")
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g,"UUID")));
  const call=async(method,path,body)=>{
    const response=await fetch(base+path,{method,headers,body:body===undefined?undefined:JSON.stringify(body),signal:AbortSignal.timeout(30000)});
    let json=null;try{json=await response.json();}catch{}
    return [response.status,json];
  };
  const rec=(name,value)=>{log.push([name,norm(value)]);console.error(label,name,JSON.stringify(value).slice(0,700));};
  const mode=async(permission_mode)=>(await call("PUT","/api/assistant/settings",{permission_mode}))[0];
  const chat=async()=>(await call("POST","/api/project/__assistant__/chat/sessions",{assistant:true,providerId:"claude",title:"Tool family"}))[1].data.id;

  // One turn: the scripted line, every card shown, what the user did with it, every tool result.
  // `onCard(frame)` answers true / false, or "cancel" to stop the turn instead of answering.
  // `onFrame(frame, ws)` sees every frame the sending socket gets (the Assistant's screen requests arrive here, to be answered).
  // `opts`: `clientId` names the sending tab, `viewer: false` makes it a socket that belongs to no screen, `onChat(id)` runs
  // once the chat exists and before the sending socket opens (to attach another device to it), `chatId` runs the turn in that
  // Assistant chat instead of a new one.
  async function turn(line,onCard=()=>true,onFrame=()=>{},opts={}){
    const id=opts.chatId??await chat();
    await opts.onChat?.(id);
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/__assistant__/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token)
      +(opts.clientId?"&clientId="+opts.clientId:"")+(opts.viewer===false?"&viewer=0":""));
    const out={cards:[],resolved:[],results:[],done:null};
    Object.defineProperty(out,"chat",{value:id,enumerable:false});
    let sent=false,cancelled=false;
    try{
      await new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>reject(Error("tool turn timed out: "+line)),60000);
        ws.onmessage=async e=>{
          const f=JSON.parse(e.data);
          await onFrame(f,ws);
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
  // `ASSISTANT: tool <name> <json>`: one call of any Assistant tool.
  const tool=(name,input={})=>`tool ${name} ${JSON.stringify(input)}`;
  // Calls that must ask nobody, in one turn: `items` are [label, input]; every one must answer, none may show a card.
  const refusals=async(name,toolName,items,after=async()=>null)=>{
    const out=await turn("seq "+JSON.stringify(items.map(([,input])=>[toolName,input])));
    assert.deepEqual([out.cards,out.resolved],[[],[]],name+": a card was shown: "+JSON.stringify(out.cards));
    assert.equal(out.results.length,items.length,name+": every call answers");
    rec(name,{calls:items.map(([label],i)=>[label,out.results[i]]),after:await after()});
  };
  return {label,port,token,call,rec,mode,chat,turn,tool,refusals,log,norm};
}

// A turn that asked nobody must not have shown, nor resolved, a card.
export function assertNoCard(out,what){assert.deepEqual([out.cards,out.resolved],[[],[]],what+": a card was shown: "+JSON.stringify(out.cards));}

// `opts.scrub(jsonText,label)` rewrites each server's log text before it is normalised (its own scratch folders, commit ids).
export async function runPaired(name,scenario,opts={}){
  const logs=[];
  for(const [label,port,home,file,query] of servers){
    assert.ok(home&&home.startsWith("/scratch/"),"scratch home required");
    const db=new Database(home+"/"+file,{readonly:true});
    const {token}=db.query(query).get();
    db.close();
    const log=await scenario(makeKit(label,port,token,home,v=>v,opts.scrub?s=>opts.scrub(s,label):undefined));
    console.log("RAN",name,"scenario",label,port,log.length,"steps");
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
  console.log("PASS",name,"matches the reference");
}
