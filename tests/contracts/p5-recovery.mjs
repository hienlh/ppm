import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import {mkdtempSync,readFileSync,existsSync} from "node:fs";
for (const warmup of [false,true]) for(const [port,home,file,sql] of [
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
  const project=warmup?"death-warm":"death-first";
  await post("/api/projects",{name:project,path:cwd});
  const {id}=await post("/api/project/"+project+"/chat/sessions",{providerId:"claude",title:"Death"});
  let pid;
  async function turn(content,kill=false){
    const frames=[];
    const ws=new WebSocket("ws://127.0.0.1:"+port+"/ws/project/"+project+"/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{ws.close();reject(Error("port "+port+" timed out: "+frames.map(f=>f.type).join(",")))},30000);
      ws.onmessage=e=>{
        try{
          const f=JSON.parse(e.data);frames.push(f);
          if(f.type==="session_state")ws.send(JSON.stringify({type:"message",content,clientMessageId:crypto.randomUUID(),permissionMode:"default"}));
          if(f.type==="text" && kill && !pid){
            pid=Number(readFileSync(cwd+"/cli.pid","utf8").trim());
            assert(pid>1);assert.equal(readFileSync("/proc/"+pid+"/comm","utf8").trim().includes("claude"),true);
            process.kill(pid,"SIGKILL");
          }
          if(f.type==="done" || (kill && f.type==="phase_changed" && f.phase==="idle" && frames.some(v=>v.type==="error"))){clearTimeout(timer);ws.close();resolve();}
        }catch(e){clearTimeout(timer);ws.close();reject(e);}
      };
    });
    return frames;
  }
  if(warmup){const warm=await turn("fixture warmup");
  assert.equal(warm.filter(f=>f.type==="text").map(f=>f.content).join(""),"Reply to: fixture warmup");}
  const dead=await turn("slow fixture answer",true);
  assert.equal(dead.filter(f=>f.type==="error").length,1);
  for(let i=0;i<100&&existsSync("/proc/"+pid);i++)await Bun.sleep(20);
  assert(!existsSync("/proc/"+pid),"killed child was not reaped");
  const after=await turn("fixture recovered");
  assert.equal(after.filter(f=>f.type==="text").map(f=>f.content).join(""),"Reply to: fixture recovered",JSON.stringify({port,frames:after.map(f=>[f.type,f.resultSubtype,f.message])}));
  console.log("PASS port",port,warmup?"existing session":"first turn","SIGKILL ends turn with one visible error, reaps child, follow-up succeeds");
}
