import assert from "node:assert/strict";
import {mkdirSync,writeFileSync,readFileSync} from "node:fs";
import {execFileSync} from "node:child_process";
import {Database} from "bun:sqlite";

async function check(port,home,file,lookup){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(lookup).get();db.close();
  const url="http://127.0.0.1:"+port;
  const post=(path,body)=>fetch(url+"/api/"+path,{method:"POST",headers:{authorization:"Bearer "+token,"content-type":"application/json"},body:JSON.stringify(body)});
  for(const [headers,status] of [[{},401],[{authorization:"Bearer "+token},401],[{origin:url},403]]){
    assert.equal((await fetch(url+"/api/design-mcp",{method:"POST",headers})).status,status);
  }
  const dir="/scratch/check-"+port;
  mkdirSync(dir+"/designs/demo",{recursive:true});
  writeFileSync(dir+"/designs/demo/index.html","<h1>Sample</h1>");
  writeFileSync(dir+"/designs/demo/design.json",JSON.stringify({title:"Demo",entry:"index.html"}));
  writeFileSync(dir+"/designs/DESIGN.md","# Scratch system");
  const git=(...args)=>execFileSync("git",["-C",dir,...args],{encoding:"utf8"}).trim();
  git("init","-q");git("add","designs");git("-c","user.name=fixture","-c","user.email=fixture@example.invalid","commit","-qm","initial");
  const commit=git("rev-parse","HEAD");
  assert((await (await post("projects",{name:"studio",path:dir})).json()).ok);
  const project="project/studio/";
  const result=await (await post(project+"chat/sessions",{providerId:"claude",title:"Canvas check",designSlug:"demo"})).json();
  assert(result.ok,JSON.stringify(result));const id=result.data.id;
  const live=url.replace("http","ws");
  const global=new WebSocket(live+"/ws/global?token="+encodeURIComponent(token));
  const report={file:"index.html",frame:"phone",viewport:{width:320,height:640},page:{width:340,height:640},counts:{offscreen:2},findings:[{kind:"offscreen",message:"wide element",element:"h1"}]};
  let requests=0;let socket;
  try{
    await new Promise((resolve,reject)=>{global.onmessage=e=>{if(JSON.parse(e.data).type==="global_ready")resolve();};global.onerror=reject;});
    const outputs=[];
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(Error("canvas timed out "+port+" "+JSON.stringify(outputs))),45000);
      global.onmessage=async e=>{
        try{
          const event=JSON.parse(e.data);
          if(event.type!=="design:check_request")return;
          assert.equal(event.projectName,"studio");assert.equal(event.slug,"demo");assert.equal(event.screenshot,requests===1);
          const answer=(slug,body)=>post(project+"designs/"+slug+"/check/"+event.requestId,body);
          assert.equal((await answer("wrong",report)).status,404);
          assert.equal((await answer("demo",{})).status,400);
          const body=event.screenshot?{...report,screenshot:{dataUrl:"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC",width:1,height:1}}:report;
          assert.equal((await answer("demo",body)).status,200);
          assert.equal((await answer("demo",report)).status,404);requests++;
        }catch(err){clearTimeout(timer);reject(err);}
      };
      socket=new WebSocket(live+"/ws/project/studio/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
      let started=false;
      socket.onmessage=e=>{
        const f=JSON.parse(e.data);
        if(f.type==="session_state"&&!started){started=true;socket.send(JSON.stringify({type:"message",content:"CANVAS: text\nCANVAS: image",permissionMode:"acceptEdits",clientMessageId:crypto.randomUUID()}));}
        if(f.type==="approval_request")socket.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved:true}));
        if(f.type==="tool_result")outputs.push(typeof f.output==="string"?JSON.parse(f.output):f.output);
        if(f.type==="done"){clearTimeout(timer);resolve();}
      };
    });
    assert.equal(requests,2);assert.match(outputs[1][1].text,/^\[image/);assert.match(outputs[0][0].text,/2 problems found/);
    for(const block of outputs[1]){
      const file=/^\[Image: source: (\/scratch\/home\/\.claude\/projects\/[^\]]+\/tool-results\/mcp-ppm-design-blob-[^/]+\.png)\]$/.exec(block.text);
      if(file){block.text="[Image: fixture PNG "+readFileSync(file[1]).toString("base64")+"]";}
    }
    const history=url+"/api/"+project+"designs/demo/history";
    const headers={authorization:"Bearer "+token};
    const until=Date.now()+10000;
    let snapshots,system;
    do {
      snapshots=(await (await fetch(history,{headers})).json()).data;
      system=(await (await fetch(url+"/api/"+project+"designs/systems/default",{headers})).json()).data;
      if(snapshots?.some(entry=>entry.reason==="turn") && system?.builtFrom)break;
      await Bun.sleep(100);
    }while(Date.now()<until);
    const turns=snapshots.filter(entry=>entry.reason==="turn");
    assert.equal(turns.length,1);
    assert.equal(turns[0].sessionId,id);
    assert.equal(system.builtFrom.commit,commit);
    assert.equal(readFileSync(dir+"/designs/demo/.design/history/"+turns[0].id+"/files/index.html","utf8"),"<h1>Sample</h1>");
    return outputs;
  }finally{global.close();socket?.close();}
}
const ts=await check(process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'");
const rs=await check(process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth");
assert.deepEqual(rs,ts);
console.log("PASS design-bound MCP provider, canvas notification, scoped one-use answer and findings");
