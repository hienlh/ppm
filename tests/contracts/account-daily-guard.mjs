import assert from "node:assert/strict";

/**
 * The refusal both servers owe the fixture's "guard" account at `now`, to the letter. Its week starts at 00:00 UTC of
 * the day it is read (`account-fixture-codex.py`) and the guard counts Monday-to-Friday dates by the machine's calendar
 * (ppm/232), so the day depends on the hour as well: at +07 before 07:00 that start still falls on yesterday's date.
 * The servers, the fixture and this file run in one sandbox, so in one zone.
 */
export function guardRefusal(now=new Date()){
  const start=new Date(Math.floor(now/864e5)*864e5);
  let day=0;
  for(const date=new Date(start.getFullYear(),start.getMonth(),start.getDate());date<=now;date.setDate(date.getDate()+1)){
    if(date.getDay()!==0&&date.getDay()!==6)day++;
  }
  return "Daily guard reached: 50% used; weekday "+day+"/5 allows "+day*20+"%. The cap increases on weekdays only. Turn off Daily guard on this account to continue.";
}

/**
 * The daily guard (TS `dailyGuardState`) in the chat selector: a new chat skips an account whose weekly-only plan is
 * over its weekday cap, a chat bound to one lets go of it, and with every usable account held back the turn is
 * refused in the guard's words. The fixture's "guard" account is half used on a plan with only a weekly window
 * that started within the last 24 hours: at most two dates count (40%), so it is over the cap on any day while under
 * the 95% that skips an account without a guard; "free" has the guard switched off.
 */
export async function dailyGuard(clients,ports){
  const route="/api/project/account-test/chat/sessions";
  async function turn(i,body){
    const c=clients[i];
    const [,session]=await c(route,"POST",{providerId:"codex",...body},true);
    const ws=new WebSocket("ws://127.0.0.1:"+ports[i]+"/ws/project/account-test/chat/"+session.data.id+"?providerId=codex&token="+encodeURIComponent(c.password));
    try{return await new Promise((resolve,reject)=>{
      let sent=false,answer="";const errors=[];
      const timer=setTimeout(()=>reject(Error("daily guard turn timeout "+JSON.stringify(errors))),30000);
      ws.onmessage=e=>{
        const f=JSON.parse(e.data);
        if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content:"guard identity",clientMessageId:crypto.randomUUID()}));}
        if(f.type==="text")answer+=f.content;
        if(f.type==="error")errors.push(f.message);
        if(f.type==="done"){clearTimeout(timer);resolve({answer,errors});}
      };
    })}finally{ws.close()}
  }
  const enroll=async(c,label)=>(await c("/api/codex-accounts/api-key","POST",{apiKey:"fixture-"+label,label},true))[1].data.id;
  // A new account starts with the guard off (ppm/232): the one meant to be under its guard turns it on.
  const enrollGuarded=async(c,label)=>{const id=await enroll(c,label);assert.equal((await c("/api/codex-accounts/"+id,"PATCH",{dailyGuardEnabled:true},true))[0],200);return id;};
  const refusal=guardRefusal();
  const results=[];
  for(const [i,c] of clients.entries()){
    const [,listed]=await c("/api/codex-accounts","GET",undefined,true);
    for(const a of listed.data.accounts)await c("/api/codex-accounts/"+a.id,"DELETE",undefined,true);
    assert.equal((await c("/api/codex-accounts/strategy","PUT",{strategy:"fill-first"},true))[0],200);
    // fill-first takes the oldest account: without the guard every scenario below would land on "guard".
    const guard=await enrollGuarded(c,"guard");
    const free=await enroll(c,"free");
    assert.equal((await c("/api/codex-accounts/"+free,"PATCH",{dailyGuardEnabled:false},true))[0],200);
    const seen={};
    seen.fresh=await turn(i,{});
    seen.bound=await turn(i,{accountId:guard});
    const guard2=await enrollGuarded(c,"guard");
    assert.equal((await c("/api/codex-accounts/"+free,"PATCH",{status:"disabled"},true))[0],200);
    seen.refused=await turn(i,{});
    for(const id of [guard,free,guard2])await c("/api/codex-accounts/"+id,"DELETE",undefined,true);
    results.push(seen);
  }
  // Midnight passed on the way and the day moved: run it again, on one day.
  if(guardRefusal()!==refusal)return dailyGuard(clients,ports);
  const [ts,rs]=results;
  console.log("daily guard",JSON.stringify(ts));
  for(const seen of results){
    assert.deepEqual([seen.fresh.answer,seen.fresh.errors],["free",[]],"a new chat skips the account under its guard");
    assert.deepEqual([seen.bound.answer,seen.bound.errors],["free",[]],"a chat bound to it lets go");
    assert.equal(seen.refused.answer,"");
    assert.equal(seen.refused.errors.length,1);
    assert.equal(seen.refused.errors[0],refusal);
  }
  assert.deepEqual(rs,ts);
}

/**
 * TS `dailyGuardError`: a live chat checks its own account's daily guard before every turn. One chat on one socket
 * runs three turns on "guard" (the oldest, so fill-first takes it): the first with its guard off, the second after
 * the guard is switched on (refused in the guard's words, not moved to "free"), the third after it is off again.
 */
export async function dailyGuardEveryTurn(clients,ports){
  const route="/api/project/account-test/chat/sessions";
  const enroll=async(c,label)=>(await c("/api/codex-accounts/api-key","POST",{apiKey:"fixture-"+label,label},true))[1].data.id;
  const refusal=guardRefusal();
  const results=[];
  for(const [i,c] of clients.entries()){
    const [,listed]=await c("/api/codex-accounts","GET",undefined,true);
    for(const a of listed.data.accounts)await c("/api/codex-accounts/"+a.id,"DELETE",undefined,true);
    assert.equal((await c("/api/codex-accounts/strategy","PUT",{strategy:"fill-first"},true))[0],200);
    const guard=await enroll(c,"guard");
    const free=await enroll(c,"free");
    const setGuard=async(id,on)=>assert.equal((await c("/api/codex-accounts/"+id,"PATCH",{dailyGuardEnabled:on},true))[0],200);
    await setGuard(guard,false);
    await setGuard(free,false);
    const [,session]=await c(route,"POST",{providerId:"codex"},true);
    const ws=new WebSocket("ws://127.0.0.1:"+ports[i]+"/ws/project/account-test/chat/"+session.data.id+"?providerId=codex&token="+encodeURIComponent(c.password));
    const seen=[];
    try{
      let pending=null;
      ws.onmessage=e=>{
        const f=JSON.parse(e.data);
        if(f.type==="session_state"&&pending?.waitingForState){pending.waitingForState=false;pending.send();}
        if(!pending||pending.waitingForState)return;
        if(f.type==="text")pending.answer+=f.content;
        if(f.type==="error")pending.errors.push(f.message);
        if(f.type==="turn_stop")pending.stopped=f.stop.subtype??null;
        if(f.type==="done"){const p=pending;pending=null;p.resolve({answer:p.answer,errors:p.errors,stopped:p.stopped,result:f.resultSubtype});}
      };
      const turn=(first)=>new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>reject(Error("daily guard live turn timeout")),30000);
        pending={answer:"",errors:[],stopped:undefined,waitingForState:first,
          send:()=>ws.send(JSON.stringify({type:"message",content:"guard identity",clientMessageId:crypto.randomUUID()})),
          resolve:v=>{clearTimeout(timer);resolve(v);}};
        if(!first)pending.send();
      });
      seen.push(await turn(true));
      await setGuard(guard,true);
      seen.push(await turn(false));
      await setGuard(guard,false);
      seen.push(await turn(false));
    }finally{ws.close()}
    for(const id of [guard,free])await c("/api/codex-accounts/"+id,"DELETE",undefined,true);
    results.push(seen);
  }
  // Midnight passed on the way and the day moved: run it again, on one day.
  if(guardRefusal()!==refusal)return dailyGuardEveryTurn(clients,ports);
  const [ts,rs]=results;
  console.log("daily guard every turn",JSON.stringify(ts));
  for(const seen of results){
    assert.deepEqual([seen[0].answer,seen[0].errors],["guard",[]],"the first turn runs on the oldest account");
    assert.equal(seen[1].answer,"","the second turn is refused, not moved to another account");
    assert.equal(seen[1].errors.length,1);
    assert.equal(seen[1].errors[0],refusal);
    assert.equal(seen[1].result,"error_during_execution");
    assert.deepEqual([seen[2].answer,seen[2].errors],["guard",[]],"with the guard off again the chat goes on on its account");
  }
  assert.deepEqual(rs,ts);
}

/**
 * TS `codexLoginForListing`: the Codex model list is read on the login a new chat would get. With every account held
 * by its daily guard there is nothing to read on (an empty list, never the machine's own login); with "free" left,
 * the list is read on it; and that list is answered again while it is under five minutes old, though a new chat would
 * now be refused. The empty case runs first: TS keeps a list it read for five minutes, and an empty one never.
 */
export async function modelListing(clients){
  const enroll=async(c,label)=>(await c("/api/codex-accounts/api-key","POST",{apiKey:"fixture-"+label,label},true))[1].data.id;
  // A new account starts with the guard off (ppm/232): the one meant to be under its guard turns it on.
  const enrollGuarded=async(c,label)=>{const id=await enroll(c,label);assert.equal((await c("/api/codex-accounts/"+id,"PATCH",{dailyGuardEnabled:true},true))[0],200);return id;};
  const results=[];
  for(const c of clients){
    const [,listed]=await c("/api/codex-accounts","GET",undefined,true);
    for(const a of listed.data.accounts)await c("/api/codex-accounts/"+a.id,"DELETE",undefined,true);
    assert.equal((await c("/api/codex-accounts/strategy","PUT",{strategy:"fill-first"},true))[0],200);
    // Two accounts half used on a weekly-only plan that started today: both over their guard on any day.
    const guards=[await enrollGuarded(c,"guard"),await enrollGuarded(c,"guard")];
    const list=async()=>{const [status,body]=await c("/api/project/account-test/chat/providers/codex/models","GET",undefined,true);return [status,body.data];};
    const seen={};
    seen.held=await list();
    const free=await enroll(c,"free");
    assert.equal((await c("/api/codex-accounts/"+free,"PATCH",{dailyGuardEnabled:false},true))[0],200);
    seen.free=await list();
    // A list read is kept for five minutes (TS modelsCache): with "free" gone a new chat would be refused, and the list
    // read a moment ago is still the answer.
    await c("/api/codex-accounts/"+free,"DELETE",undefined,true);
    seen.cached=await list();
    for(const id of guards)await c("/api/codex-accounts/"+id,"DELETE",undefined,true);
    results.push(seen);
  }
  const [ts,rs]=results;
  console.log("model listing",JSON.stringify(ts));
  for(const seen of results){
    assert.deepEqual(seen.held,[200,[]],"every account held by its guard: nothing is read, not the machine's own login");
    assert.deepEqual(seen.free[0],200);
    assert.deepEqual(seen.free[1].map(m=>m.value),["model-free"],"the list is read on the account a new chat would get");
    assert.deepEqual(seen.cached,seen.free,"a list read within five minutes is answered again");
  }
  assert.deepEqual(rs,ts);
}
