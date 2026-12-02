// Paired contract for the cards a project's chats wait on, mirrored for the PPM Assistant (`manager-signals.ts` with
// `chat-waiting-card-signals.ts` and `ordinary-chat-cards.ts`), against the pinned TypeScript:
//  - an ordinary chat's approval becomes an `approval` card naming the chat, resolved "Answered in the chat";
//  - a manager chat's approval becomes its manager's card (no `chat`), resolved "Answered in the manager chat";
//  - a question becomes a `question` card titled by its first question; a stopped turn resolves it "No longer waiting";
//  - two cards in one turn: the second is mirrored as soon as it waits (queued or shown, as the CLI asks);
//  - a card left in front of its chat is marked overdue (`PPM_APPROVAL_OVERDUE_MS=3000` on both servers).
// Each step records the project's cards as the Assistant's card list shows them, while a card waits and after it ends.
import assert from "node:assert/strict";
import {mkdirSync} from "node:fs";
import {runPaired} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const sleep=ms=>new Promise(r=>setTimeout(r,ms));

await runPaired("Assistant mirror cards",async kit=>{
  const {call,rec,label,port,token}=kit;
  const root=H+"/mirror-"+label;
  mkdirSync(root+"/site",{recursive:true});
  assert.equal((await call("POST","/api/projects",{path:root+"/site",name:"site"}))[0],201);

  // The project's cards, as the Assistant lists them; each named by the chat it belongs to.
  const cards=async names=>{
    const data=(await call("GET","/api/assistant/cards?project=site"))[1]?.data;
    const list=(Array.isArray(data)?data:data?.cards??[]).slice().sort((a,b)=>a.createdAt-b.createdAt||String(a.title).localeCompare(String(b.title)));
    return list.map(c=>{
      const {requestId,waitingSince,expiresAt,...payload}=c.payload??{};
      const answer=c.answer?{by:c.answer.by,channel:c.answer.channel,note:c.answer.note,approved:c.answer.approved}:null;
      return {kind:c.kind,title:c.title,status:c.status,chat:names[c.sessionId]??c.sessionId,project:c.projectName,
        requestId:typeof requestId==="string"&&requestId.length>0,waitingSince:typeof waitingSince==="number",expiresAt:typeof expiresAt==="number",payload,answer};
    });
  };
  // One user turn in a chat that asks before running tools; `onCard(frame, n)` answers each card: true, false or "cancel".
  const runChat=(id,content,onCard)=>new Promise((resolve,reject)=>{
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/site/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
    const timer=setTimeout(()=>{ws.close();reject(Error("chat run timed out: "+content));},90000);
    let sent=false,n=0,cancelled=false;
    const finish=done=>{clearTimeout(timer);ws.close();resolve({done,cards:n});};
    ws.onmessage=async e=>{
      const f=JSON.parse(e.data);
      if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content,permissionMode:"default",clientMessageId:crypto.randomUUID()}));}
      if(f.type==="approval_request"){
        const answer=await onCard(f,n++);
        if(answer==="cancel"){cancelled=true;ws.send(JSON.stringify({type:"cancel"}));}
        else ws.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved:answer}));
      }
      if(f.type==="done")finish(f.resultSubtype??null);
      if(cancelled&&f.type==="phase_changed"&&f.phase==="idle")finish("stopped");
    };
  });
  // The cards once every mirror has caught up with the chat (the listeners run after the frame).
  const settled=async(names,check)=>{
    for(let i=0;i<40;i++){const c=await cards(names);if(check(c))return c;await sleep(150);}
    return cards(names);
  };

  const chat=(await call("POST","/api/project/site/chat/sessions",{providerId:"claude",title:"Fix chat"}))[1].data.id;
  const manager=(await call("POST","/api/project/site/chat/sessions",{providerId:"claude",title:"Site manager"}))[1].data.id;
  assert.equal((await call("PUT","/api/assistant/managers/site",{sessionId:manager}))[0],200);
  const names={[chat]:"chat",[manager]:"manager"};

  // An ordinary chat's approval, answered in the chat.
  let seen=null;
  const a=await runChat(chat,"RUN: touch built.txt",async()=>{seen=await settled(names,c=>c.length>=1);return true;});
  rec("chat approval: while it waits",seen);
  rec("chat approval: answered",{run:a,cards:await settled(names,c=>c.every(x=>x.status!=="open"))});

  // The manager chat's approval: its manager's card.
  const m=await runChat(manager,"RUN: touch managed.txt",async()=>{seen=await settled(names,c=>c.length>=2);return true;});
  rec("manager approval: while it waits",seen.slice(1));
  rec("manager approval: answered",{run:m,cards:(await settled(names,c=>c.every(x=>x.status!=="open"))).slice(1)});

  // A question, left until it is overdue, then the turn is stopped.
  const ask={questions:[{question:"Which branch should I build?",header:"Branch",options:[{label:"main",description:"The release branch"},{label:"dev",description:"Work in progress"}],multiSelect:false}]};
  const q=await runChat(chat,"TOOL: "+JSON.stringify({name:"AskUserQuestion",input:ask}),async()=>{
    seen=await settled(names,c=>c.length>=3);
    rec("question: while it waits",seen.slice(2));
    rec("question: overdue",(await (async()=>{await sleep(4500);return settled(names,c=>c[2]?.waitingSince);})()).slice(2));
    return "cancel";
  });
  rec("question: stopped",{run:q,cards:(await settled(names,c=>c.every(x=>x.status!=="open"))).slice(2)});

  // Two cards in one turn: both mirrored, each resolved as it is answered (the second refused).
  const two=await runChat(chat,"RUN: touch one.txt\nRUN: touch two.txt",async(_f,n)=>{
    await sleep(500);
    rec("two cards: at card "+(n+1),(await cards(names)).slice(3));
    return n===0;
  });
  rec("two cards: answered",{run:two,cards:(await settled(names,c=>c.every(x=>x.status!=="open"))).slice(3)});
  return kit.log;
},{scrub:(text,label)=>text.replaceAll("mirror-"+label,"mirror-SIDE")});
