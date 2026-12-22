import assert from "node:assert/strict";

export async function retries(clients,ports){
  async function run(i,scenario,provider="claude"){
    const c=clients[i], route="/api/project/account-test/chat/sessions";
    const [,session]=await c(route,"POST",{providerId:provider},true);
    const ws=new WebSocket("ws://127.0.0.1:"+ports[i]+"/ws/project/account-test/chat/"+session.data.id+"?providerId="+provider+"&token="+encodeURIComponent(c.password));
    try{return await new Promise((resolve,reject)=>{
      const events=[],times=[];let sent=false,start,answer="";
      const timeout=setTimeout(()=>reject(Error("Timeout "+scenario+" "+JSON.stringify(events))),145000);
      ws.onmessage=e=>{
        const f=JSON.parse(e.data);
        if(f.type==="session_state"&&!sent){sent=true;start=Date.now();ws.send(JSON.stringify({type:"message",content:scenario,clientMessageId:crypto.randomUUID()}));}
        if(f.type==="account_retry")events.push([f.type,f.reason,f.accountLabel]);
        if(f.type==="status_update"&&f.phase==="retrying"){events.push([f.type,f.message]);times.push(Date.now()-start);}
        if(f.type==="error")events.push([f.type,f.message]);
        if(f.type==="turn_stop")events.push([f.type,f.stop.subtype,f.stop.message]);
        if(f.type==="text")answer+=f.content;
        if(f.type==="done")events.push([f.type,f.resultSubtype]);
        if((f.type==="phase_changed" && f.phase==="idle" || provider==="codex" && f.type==="done") && events.some(e=>e[0]==="done" || e[0]==="error")){
          clearTimeout(timeout);resolve({events,times,answer,elapsed:Date.now()-start});
        }
      };
    })}finally{ws.close()}
  }
  async function freshClaude(c){
    const [,rows]=await c("/api/accounts","GET",undefined,true);
    for(const a of rows.data)await c("/api/accounts/"+a.id,"DELETE",undefined,true);
    await c("/api/accounts/settings","PUT",{cooldownEnabled:true},true);
    const [,url]=await c("/api/accounts/oauth/url","GET",undefined,true);
    const [status]=await c("/api/accounts/oauth/exchange","POST",{code:"fixture-code",state:url.data.state},true);
    assert.equal(status,200);
  }
  async function claude(scenario){
    await Promise.all(clients.map(freshClaude));
    const [ts,rs]=await Promise.all(clients.map((_,i)=>run(i,scenario)));
    console.log("retry transcript",scenario,JSON.stringify([ts,rs]));
    assert.deepEqual(rs.events,ts.events);
    // ppm/62: the renewed token restarts the CLI, which first closes out an orphaned background task with an empty
    // task-notification result; that is not the end of the turn, and the answer still arrives.
    if(scenario==="fixture-401" || scenario==="fixture-401-orphan"){
      assert(ts.events.some(e=>e[0]==="account_retry"));
      assert.deepEqual([ts.answer,rs.answer],["same-account-renewed","same-account-renewed"]);
    }
    // ppm/200: the same after the turn had written text; the resumed CLI is told to carry on, not sent the prompt again.
    if(scenario==="fixture-401-orphan-mid")assert.deepEqual([ts.answer,rs.answer],["partial carried-on","partial carried-on"]);
    if(scenario.startsWith("fixture-result-")){
      for(const trace of [ts,rs]){
        assert.equal(trace.times.length,1);
        assert(trace.elapsed-trace.times[0]>=14900);
        assert.deepEqual(trace.events.at(-1),["done","success"]);
      }
    }
    if(scenario==="fixture-429" || scenario==="fixture-overloaded"){
      for(const trace of [ts,rs]){
        assert.equal(trace.times.length,3);const [a,b,c]=trace.times;
        assert(b-a>=14900 && c-b>=29900 && trace.elapsed-c>=59900);
      }
    }
  }
  await claude("fixture-401");
  await claude("fixture-401-orphan");
  await claude("fixture-401-orphan-mid");
  await claude("fixture-401-rejected");
  await claude("fixture-reset-time");
  const resets=[];
  for(const c of clients){
    const [,list]=await c("/api/accounts","GET",undefined,true);
    assert.equal(list.data.length,1);
    assert.equal(list.data[0].status,"cooldown");
    resets.push(list.data[0].cooldownUntil);
    const [created]=await c("/api/accounts","POST",{apiKey:"fixture-bob"},true);
    assert.equal(created,200);
  }
  assert(Number.isFinite(resets[0]) && resets[0]>Date.now()/1000);
  assert.equal(resets[1],resets[0]);
  const next=await Promise.all(clients.map((_,i)=>run(i,"ordinary next turn")));
  assert.deepEqual(next.map(t=>t.answer),["bob","bob"]);
  for(const scenario of ["fixture-codex-limit","fixture-codex-auth"]){
    for(const c of clients){
      const base="/api/codex-accounts";
      const [,list]=await c(base,"GET",undefined,true);
      for(const a of list.data.accounts)await c(base+"/"+a.id,"DELETE",undefined,true);
      assert.equal((await c(base+"/api-key","POST",{apiKey:"fixture-room",label:"Room"},true))[0],201);
    }
    const [ts,rs]=await Promise.all(clients.map((_,i)=>run(i,scenario,"codex")));
    console.log("retry transcript",scenario,JSON.stringify([ts,rs]));
    assert.deepEqual(rs.events,ts.events);
    assert.equal(ts.events.at(-1)[1],scenario==="fixture-codex-auth"?"error_during_execution":"success");
    for(const c of clients){
      const base="/api/codex-accounts";
      const [,list]=await c(base,"GET",undefined,true);
      assert.equal(list.data.accounts[0].signedOut,scenario==="fixture-codex-auth");
      assert.equal((await c(base+"/api-key","POST",{apiKey:"fixture-next",label:"Next"},true))[0],201);
    }
    const next=await Promise.all(clients.map((_,i)=>run(i,"ordinary next turn","codex")));
    assert.deepEqual(next.map(t=>t.answer),["next","next"]);
  }
  await claude("fixture-overloaded");
  await claude("fixture-429");
  await claude("fixture-result-overload");
  await claude("fixture-result-limit");
}
