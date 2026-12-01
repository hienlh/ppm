import assert from "node:assert/strict";

export async function retries(clients,ports){
  async function run(i,scenario){
    const c=clients[i], route="/api/project/account-test/chat/sessions";
    const [,session]=await c(route,"POST",{providerId:"claude"},true);
    const ws=new WebSocket("ws://127.0.0.1:"+ports[i]+"/ws/project/account-test/chat/"+session.data.id+"?providerId=claude&token="+encodeURIComponent(c.password));
    try{return await new Promise((resolve,reject)=>{
      const events=[],times=[];let sent=false,start;
      const timeout=setTimeout(()=>reject(Error("Timeout "+scenario+" "+JSON.stringify(events))),145000);
      ws.onmessage=e=>{
        const f=JSON.parse(e.data);
        if(f.type==="session_state"&&!sent){sent=true;start=Date.now();ws.send(JSON.stringify({type:"message",content:scenario,clientMessageId:crypto.randomUUID()}));}
        if(f.type==="account_retry")events.push([f.type,f.reason,f.accountLabel]);
        if(f.type==="status_update"&&f.phase==="retrying"){events.push([f.type,f.message]);times.push(Date.now()-start);}
        if(f.type==="error")events.push([f.type,f.message]);
        if(f.type==="done")events.push([f.type,f.resultSubtype]);
        if(f.type==="phase_changed" && f.phase==="idle" && events.some(e=>e[0]==="done" || e[0]==="error")){
          clearTimeout(timeout);resolve({events,times,elapsed:Date.now()-start});
        }
      };
    })}finally{ws.close()}
  }
  for(const c of clients){
    const [,rows]=await c("/api/accounts","GET",undefined,true);
    for(const a of rows.data)await c("/api/accounts/"+a.id,"DELETE",undefined,true);
    await c("/api/accounts/settings","PUT",{cooldownEnabled:true},true);
    const [,url]=await c("/api/accounts/oauth/url","GET",undefined,true);
    const [status]=await c("/api/accounts/oauth/exchange","POST",{code:"fixture-code",state:url.data.state},true);
    assert.equal(status,200);
  }
  for(const scenario of ["fixture-401","fixture-overloaded","fixture-429","fixture-reset-time"]){
    const [ts,rs]=await Promise.all(clients.map((_,i)=>run(i,scenario)));
    console.log("retry transcript",scenario,JSON.stringify([ts,rs]));
    assert.deepEqual(rs.events,ts.events);
    if(scenario==="fixture-401")assert(ts.events.some(e=>e[0]==="account_retry"));
    if(scenario==="fixture-429" || scenario==="fixture-overloaded"){
      for(const trace of [ts,rs]){
        assert.equal(trace.times.length,3);const [a,b,c]=trace.times;
        assert(b-a>=14900 && c-b>=29900 && trace.elapsed-c>=59900);
      }
    }
  }
}
