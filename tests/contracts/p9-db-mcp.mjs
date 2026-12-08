import assert from "node:assert/strict";
import {mkdirSync} from "node:fs";
import {Database} from "bun:sqlite";

// The fixture CLI appends the tool schema to errors. Compare that JSON as data.
function output(text){
  if(text.startsWith("["))return JSON.parse(text);
  const match=/^(.*The input schema is: )(\{[^\n]*\})(\n.*)$/s.exec(text);
  return match?[match[1],JSON.parse(match[2]),match[3]]:text;
}

async function exercise(port,home,file,lookup){
  assert(home.startsWith("/scratch/"));
  const settings=new Database(home+"/"+file,{readonly:true});
  const {token}=settings.query(lookup).get();settings.close();
  const base="http://127.0.0.1:"+port;
  const post=(path,data)=>fetch(base+"/api/"+path,{method:"POST",headers:{authorization:"Bearer "+token,"content-type":"application/json"},body:JSON.stringify(data)});
  for(const [headers,status] of [[{},401],[{authorization:"Bearer "+token},401],[{origin:base},403]]){
    assert.equal((await fetch(base+"/api/db-tools-mcp",{method:"POST",headers})).status,status);
  }
  const dir="/scratch/db-mcp-"+port;
  mkdirSync(dir);
  const db=new Database(dir+"/fixture.db");
  db.exec("CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT); INSERT INTO items VALUES(1,'seed')");
  assert((await (await post("projects",{name:"demo",path:dir})).json()).ok);
  assert((await (await post("db/connections",{name:"scratch",type:"sqlite",connectionConfig:{path:dir+"/fixture.db"},aiAccess:true,readonly:true})).json()).ok);
  for (const [name,type,aiAccess] of [["Équipe","postgres",true],["Warehouse","mysql",true],["Hidden","postgres",false]]) {
    const connectionConfig={connectionString:type+"://user@127.0.0.1:1/own",singleDatabase:false,allowedDatabases:["approved"]};
    assert.equal((await post("db/connections",{name,type,connectionConfig,aiAccess})).status,201);
  }
  const id=(await (await post("project/demo/chat/sessions",{providerId:"claude",title:"DB tools fixture"})).json()).data.id;
  const ws=new WebSocket(base.replace("http","ws")+"/ws/project/demo/chat/"+id+"?providerId=claude&token="+encodeURIComponent(token));
  const steps=[
    ["db_query",{sql:"SELECT label FROM items"}],
    ["open_query",{sql:"SELECT 42"}],
    ["open_query",{connection:"éQUIPE",database:"approved",sql:"SELECT 42"}],
    ["open_query",{connection:"Warehouse",database:"approved",sql:"SELECT 42"}],
    ["open_query",{connection:"Warehouse",database:"other",sql:"SELECT 42"}],
    ["open_query",{connection:"Hidden",sql:"SELECT 42"}],
    ["open_query",{connection:"unknown",sql:"SELECT 42"}],
    ["db_execute",{sql:"UPDATE items SET label='rollback'",reason:"Verify rollback",expected_rows:2}],
    ["db_query",{sql:"SELECT label FROM items WHERE label='seed'"}],
    ["db_execute",{sql:"UPDATE items SET label='done' WHERE id=1",reason:"Verify an approved update",expected_rows:1}],
    ["db_execute",{sql:"DELETE FROM items",reason:"Test the shared password lock",expected_rows:1}]
  ];
  const content=steps.map(([name,args])=>"DBTOOL: "+JSON.stringify({name,input:{connection:"scratch",...args}})).join("\n");
  const outputs=[],origins=[];let approved=0,tabs=0,started=false;
  try{
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>reject(Error("DB tools timed out on "+port+" outputs="+JSON.stringify(outputs))),60000);
      ws.onmessage=async e=>{
        try{
          const f=JSON.parse(e.data);
          if(f.type==="session_state"&&!started){started=true;ws.send(JSON.stringify({type:"message",content,permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
          if(f.type==="tab_open"){tabs++;if(tabs>1) {assert.equal(f.query.database,"approved");assert.equal(f.query.dbType,tabs===2?"postgres":"mysql");}assert.equal(f.query.sql,"SELECT 42");ws.send(JSON.stringify({type:"tab_open_result",requestId:f.requestId,opened:true}));}
          if(f.type==="approval_request"&&f.tool==="ppm:db_execute"){
            origins.push(f.origin??null); // PPM's own card says so on the wire (TS `ppmApprovalEvent`)
            assert([1,2].includes(f.input.expectedRows));
            const path="db/ai-approvals/"+f.requestId;
            if (f.input.reason === "Test the shared password lock") {
              for (let attempt=0; attempt<4; attempt++) {
                assert.equal((await post("db/connections/export",{ppmPassword:"wrong"})).status,403);
              }
              assert.equal((await post(path,{approved:true,password:"wrong"})).status,429);
              assert.equal((await post(path,{approved:true,password:token})).status,429);
              assert.equal((await post(path,{approved:false})).status,200);
              assert.equal((await post(path,{approved:true,password:token})).status,404);
              return;
            }
            assert.equal((await post(path,{approved:true,password:"fixture-wrong"})).status,403);
            assert.equal((await post(path,{approved:true,password:token})).status,200);
            assert.equal((await post(path,{approved:true,password:token})).status,404);
            approved++;
          }else if(f.type==="approval_request"){ws.send(JSON.stringify({type:"approval_response",requestId:f.requestId,approved:true}));}
          if(f.type==="tool_result"){assert.equal(typeof f.output,"string");outputs.push(output(f.output));}
          if(f.type==="done"){clearTimeout(timer);resolve();}
        }catch(e){clearTimeout(timer);reject(e);}
      };
    });
    assert.equal(approved,2,JSON.stringify(outputs));assert.equal(tabs,3);
    assert.equal(db.query("SELECT label FROM items").get().label,"done");
    const audit=new Database(home+"/query-audit.db",{readonly:true});
    try {
      const writes=audit.query("SELECT sql,status,error,row_count,params_json,caller_ua FROM query_log WHERE source='ai' AND (sql LIKE 'UPDATE %' OR sql LIKE 'DELETE %') ORDER BY id").all();
      assert.deepEqual(writes.map(w=>w.status),["error","ok","blocked"]);
      return {outputs,origins,writes:writes.map(({params_json,...row})=>({...row,params:JSON.parse(params_json)}))};
    } finally {audit.close();}
  }finally{ws.close();db.close();}
}
const ts=await exercise(process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'");
const rs=await exercise(process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth");
assert.deepEqual(rs,ts);
console.log("PASS DB capability, read, query tab, password retry, single-use approval and committed rows");
