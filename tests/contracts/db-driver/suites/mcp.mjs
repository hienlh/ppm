import assert from "node:assert/strict";
import {mkdirSync} from "node:fs";

function canonical(value) {
  if (Array.isArray(value)) return value.map(canonical);
  if (value && typeof value === "object") return Object.fromEntries(Object.keys(value).sort().map(k=>[k,canonical(value[k])]));
  return value;
}

async function exercise(side) {
  const base = "http://127.0.0.1:"+side.port;
  const post = async (path,body) => {
    const response=await fetch(base+"/api/"+path,{method:"POST",headers:{authorization:"Bearer "+side.token,"content-type":"application/json"},body:JSON.stringify(body)});
    const result=await response.json();
    assert(result.ok,JSON.stringify(result));
    return result.data;
  };
  const path="/scratch/home/project-"+side.name;
  mkdirSync(path,{recursive:true});
  await post("projects",{name:"demo",path});
  const {id}=await post("project/demo/chat/sessions",{providerId:"claude",title:"Server DB fixture"});
  const queries=[
    "SELECT title FROM books ORDER BY id LIMIT 2",
    "SELECT 1 AS n; SELECT 2 AS n",
    "SELECT title FROM books WHERE id=-1",
    "UPDATE numbers SET label='blocked'",
    "SELECT * FROM missing_table"
  ];
  const writes=[
    ["UPDATE numbers SET label='kept' WHERE n=1",1],
    ["UPDATE numbers SET label='rolled' WHERE n=1",2],
    ["UPDATE numbers SET label='rolled' WHERE n=1; SELECT * FROM missing_mcp_table",null],
    ["UPDATE numbers SET label='declined' WHERE n=1",1],
    ["BEGIN; DELETE FROM numbers",null],
    ["INSERT INTO numbers(n,label) VALUES(6400,'before'); CREATE TABLE mcp_ddl(id INTEGER); INSERT INTO numbers(n,label) VALUES(6401,'after'); SELECT * FROM missing_mcp_table",null],
  ];
  const calls=queries.map(sql=>({name:"db_query",input:{connection:"scratch",sql,max_rows:1}}));
  for(const [sql,n] of writes)calls.push({name:"db_execute",input:{connection:"scratch",sql,reason:"paired fixture",...(n===null?{}:{expected_rows:n})}});
  const content=calls.map(call=>"DBTOOL: "+JSON.stringify(call)).join("\n");
  const ws=new WebSocket(base.replace("http","ws")+"/ws/project/demo/chat/"+id+"?providerId=claude&token="+encodeURIComponent(side.token));
  const outputs=[];
  try {
    await new Promise((resolve,reject)=>{
      let sent=false;
      const timer=setTimeout(()=>reject(Error("DB fixture timed out: "+outputs.length+" results")),60000);
      ws.onmessage=async e=>{
        try {
          const f=JSON.parse(e.data);
          if(f.type==="session_state"&&!sent){sent=true;ws.send(JSON.stringify({type:"message",content,permissionMode:"bypassPermissions",clientMessageId:crypto.randomUUID()}));}
          if(f.type==="approval_request" && f.tool==="ppm:db_execute"){
            const approved=!f.input.sql.includes("declined");
            assert.equal(f.input.dbType,side.engine);
            await post("db/ai-approvals/"+f.requestId,{approved,password:side.token});
          }
          if(f.type==="tool_result"){
            const text=f.output.replaceAll(side.database,"%DB%");
            const schema=/^(.*The input schema is: )(\{[^\n]*\})(\n.*)$/s.exec(text);
            outputs.push(text.startsWith("[")?JSON.parse(text):schema?[schema[1],JSON.parse(schema[2]),schema[3]]:text);
          }
          if(f.type==="done"){clearTimeout(timer);resolve();}
        }catch(err){clearTimeout(timer);reject(err);}
      };
    });
  }finally{ws.close();}
  assert.equal(outputs.length,calls.length);
  return outputs.map(canonical);
}

export default async function(ctx){
  await ctx.connect("scratch",{readonly:true,aiAccess:true});
  const [ts,rs]=await Promise.all(ctx.sides.map(side=>exercise({...side,engine:ctx.engine})));
  for(let i=0;i<ts.length;i++)ctx.record("DB tool result "+(i+1),{},ts[i],rs[i]);
  assert(JSON.stringify(ts[0]).includes("cut at 1 rows"));
  assert(JSON.stringify(ts[3]).includes("db_query only reads"));
  assert(JSON.stringify(ts[5]).includes("was committed: 1 row changed"));
  assert(JSON.stringify(ts[6]).includes("transaction was rolled back"));
  assert(JSON.stringify(ts[8]).includes("declined"));
  const rows=await ctx.dbCheck("approved update survived later rollbacks and a decline","SELECT label FROM numbers WHERE n=1");
  assert(JSON.stringify(rows).includes("kept"));
  const ddl=await ctx.dbCheck("DDL rollback reflects the engine transaction boundary","SELECT n FROM numbers WHERE n IN (6400,6401) ORDER BY n");
  assert.equal(ddl.length,ctx.engine==="mysql"?1:0);
  if(ctx.engine==="mysql")assert(JSON.stringify(ts.at(-1)).includes("only part of it was kept"));
}
