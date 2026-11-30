import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import {mkdtempSync,readFileSync,writeFileSync,renameSync} from "node:fs";
for(const [port,home,file,sql] of [
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"]]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(sql).get();db.close();
  const cwd=mkdtempSync("/tmp/death-fixture-");
  async function post(path,data){
    const r=await fetch("http://127.0.0.1:"+port+path,{method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify(data)});
    const body=await r.json();assert(r.ok);return body.data;
  }
  const project="missing-transcript";
  const record="/scratch/missing-"+port;
  let id;
  if(process.env.RESTARTED==="1")id=readFileSync(record,"utf8");
  else{
    await post("/api/projects",{name:project,path:cwd});
    ({id}=await post("/api/project/"+project+"/chat/sessions",{providerId:"claude",title:"Missing"}));
    writeFileSync(record,id);
  }
  async function turn(content){
    const frames=[];
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/"+project+"/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{ws.close();reject(Error("port "+port+" timed out: "+frames.map(f=>f.type).join(",")))},30000);
      ws.onmessage=e=>{
        try{
          const f=JSON.parse(e.data);frames.push(f);
          if(f.type==="session_state")ws.send(JSON.stringify({type:"message",content,clientMessageId:crypto.randomUUID(),permissionMode:"default"}));
          if(f.type==="done"){clearTimeout(timer);ws.close();resolve();}
        }catch(e){clearTimeout(timer);ws.close();reject(e);}
      };
    });
    return frames;
  }
  if(process.env.RESTARTED==="1"){
    const frames=await turn("resume fixture");
    assert.equal(frames.filter(f=>f.type==="error").length,0,JSON.stringify(frames.filter(f=>f.type==="error")));
    const restored=frames.filter(f=>f.type==="session_recovered");
    assert.equal(restored.length,1,"port "+port+" recovery frames: "+frames.map(f=>f.type).join(","));
    assert.equal(restored[0].turns,1);
    assert.equal(restored[0].entries[0].user,"warmup fixture");
    assert.equal(restored[0].entries[0].answer,"Reply to: warmup fixture");
    console.log("PASS port",port,"one recovery event, prior user and answer carried into fresh session");
  }else{
    const frames=await turn("warmup fixture");
    assert.equal(frames.filter(f=>f.type==="text").map(f=>f.content).join(""),"Reply to: warmup fixture");
    const file="/scratch/home/.claude/projects/"+cwd.replace(/[^A-Za-z0-9]/g,"-")+"/"+id+".jsonl";
    renameSync(file,record+"-removed.jsonl");
  }
}
