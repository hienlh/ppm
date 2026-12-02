// Paired contract for manager news reaching the PPM Assistant through the wake queue, against the pinned TypeScript:
//  - late reply: the Assistant messages its project's manager chat without waiting (`send_to_session`), the manager's turn
//    ends with text, and PPM starts one turn in the asking Assistant chat carrying that answer (`expectReply`,
//    `createLateReplySource`);
//  - claimed: the same message sent with `wait: true` is answered by the wait, and no news follows;
//  - report card: the manager reports `done` (`report_to_assistant`), and the main Assistant session gets one turn carrying
//    the report (`createCardWakeSource`), after which the card's news reads delivered.
// Each wake turn is compared by the user message PPM put in the Assistant chat's history, and what the chat holds after it.
import assert from "node:assert/strict";
import {mkdirSync} from "node:fs";
import {assertNoCard,runPaired} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const sleep=ms=>new Promise(r=>setTimeout(r,ms));

await runPaired("Assistant manager news",async kit=>{
  const {call,rec,turn,label,port,token}=kit;
  const root=H+"/news-"+label;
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
  const history=async id=>(await call("GET","/api/project/__assistant__/chat/sessions/"+id+"/messages?providerId=claude"))[1]?.data?.messages??[];
  const textOf=m=>typeof m.content==="string"?m.content:Array.isArray(m.content)?m.content.map(b=>b?.text??"").join(""):JSON.stringify(m.content);
  const userTexts=async id=>(await history(id)).filter(m=>m.role==="user").map(textOf);
  // Waits for PPM to start a turn of its own in Assistant chat `id` (a new user message) and for that turn to answer.
  const wakeTurn=async(id,before,what)=>{
    const end=Date.now()+90000;
    while(Date.now()<end){
      const msgs=await history(id);
      const users=msgs.filter(m=>m.role==="user");
      if(users.length>before&&msgs.at(-1)?.role==="assistant"&&textOf(msgs.at(-1)).includes("DONE"))return {users:users.length-before,wake:textOf(users.at(-1)),news:await newsSent()};
      await sleep(250);
    }
    throw Error("no wake turn: "+what);
  };
  // The shared-context block of the last turn PPM started on its own, as the model received it.
  const newsSent=async()=>{
    const {requests}=await (await fetch("http://127.0.0.1:8295/requests")).json();
    const prompt=requests.map(r=>r.prompt??"").filter(p=>p.includes("PPM started this turn on its own")).at(-1)??"";
    return prompt.slice(0,prompt.indexOf("</ppm-shared-context>")+"</ppm-shared-context>".length)
      .replace(/ at \d{4}-\d\d-\d\dT\d\d:\d\d(:\d\d(\.\d+)?)?Z?/g," at TIME");
  };
  const sessionTool=(name,input)=>"seq []\nVAULTTOOL: "+JSON.stringify({name,input});

  // The project's manager chat, with a first run so it has a transcript, and the main Assistant session.
  // Assigned before its first run: the reference fixes a chat's tools when its subprocess starts, so a chat made manager
  // while its subprocess lives gets `report_to_assistant` only at its next start.
  const manager=(await call("POST","/api/project/site/chat/sessions",{providerId:"claude",title:"Site manager"}))[1].data.id;
  assert.equal((await call("PUT","/api/assistant/managers/site",{sessionId:manager}))[0],200);
  rec("manager: first run",(await runChat("site",manager,"hello")).done);
  const me=await kit.chat();
  assert.equal((await call("PUT","/api/assistant/main-session",{sessionId:me}))[0],200);

  // Late reply: nothing waits for the manager's answer, so it comes back as news in a turn PPM starts.
  let before=(await userTexts(me)).length;
  const sent=await turn(sessionTool("send_to_session",{session_id:manager,message:"How is the build going?"}),undefined,undefined,{chatId:me});
  assertNoCard(sent,"send to the manager");
  rec("late reply: sent",{done:sent.done,delivered:JSON.parse(sent.results[0]).delivered});
  before+=1;
  rec("late reply: wake turn",await wakeTurn(me,before,"late reply"));

  // Claimed: the wait gets the manager's turn end, and no news follows.
  before=(await userTexts(me)).length;
  const waited=await turn(sessionTool("send_to_session",{session_id:manager,message:"And the tests?",wait:true}),undefined,undefined,{chatId:me});
  const answer=JSON.parse(waited.results[0]);
  rec("claimed: sent",{done:waited.done,delivered:answer.delivered,reply:answer.reply});
  await sleep(5000);
  rec("claimed: no wake turn",(await userTexts(me)).length-before);

  // Report card: the manager reports done, and the main session hears of it.
  before=(await userTexts(me)).length;
  const reported=await runChat("site",manager,"VAULTTOOL: "+JSON.stringify({name:"report_to_assistant",input:{kind:"done",title:"Build finished",body:"All checks are green."}}));
  rec("report: manager turn",{done:reported.done,results:reported.results.length});
  rec("report: wake turn",await wakeTurn(me,before,"report card"));
  const data=(await call("GET","/api/assistant/cards?project=site"))[1]?.data;
  const list=Array.isArray(data)?data:data?.cards??[];
  rec("report: cards",list.map(c=>({kind:c.kind,title:c.title,status:c.status,wake:c.wake})));
  return kit.log;
},{scrub:(text,label)=>text.replaceAll("news-"+label,"news-SIDE")});
