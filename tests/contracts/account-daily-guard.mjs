import assert from "node:assert/strict";

/**
 * The daily guard (TS `dailyGuardState`) in the chat selector: a new chat skips an account whose weekly-only plan is
 * over its weekday cap, a chat bound to one lets go of it, and with every usable account held back the turn is
 * refused in the guard's words. The fixture's "guard" account is half used on a plan with only a weekly window
 * that started today, so it is over the cap on any day while under the 95% that skips an account without a guard;
 * "free" has the guard switched off.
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
  const results=[];
  for(const [i,c] of clients.entries()){
    const [,listed]=await c("/api/codex-accounts","GET",undefined,true);
    for(const a of listed.data.accounts)await c("/api/codex-accounts/"+a.id,"DELETE",undefined,true);
    assert.equal((await c("/api/codex-accounts/strategy","PUT",{strategy:"fill-first"},true))[0],200);
    // fill-first takes the oldest account: without the guard every scenario below would land on "guard".
    const guard=await enroll(c,"guard");
    const free=await enroll(c,"free");
    assert.equal((await c("/api/codex-accounts/"+free,"PATCH",{dailyGuardEnabled:false},true))[0],200);
    const seen={};
    seen.fresh=await turn(i,{});
    seen.bound=await turn(i,{accountId:guard});
    const guard2=await enroll(c,"guard");
    assert.equal((await c("/api/codex-accounts/"+free,"PATCH",{status:"disabled"},true))[0],200);
    seen.refused=await turn(i,{});
    for(const id of [guard,free,guard2])await c("/api/codex-accounts/"+id,"DELETE",undefined,true);
    results.push(seen);
  }
  const [ts,rs]=results;
  console.log("daily guard",JSON.stringify(ts));
  for(const seen of results){
    assert.deepEqual([seen.fresh.answer,seen.fresh.errors],["free",[]],"a new chat skips the account under its guard");
    assert.deepEqual([seen.bound.answer,seen.bound.errors],["free",[]],"a chat bound to it lets go");
    assert.equal(seen.refused.answer,"");
    assert.equal(seen.refused.errors.length,1);
    assert.match(seen.refused.errors[0],/^Daily guard reached: 50% used; weekday (1\/5 allows 20|0\/5 allows 0)%\. The cap increases on weekdays only\. Turn off Daily guard on this account to continue\.$/);
  }
  assert.deepEqual(rs,ts);
}
