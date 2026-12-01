import assert from "node:assert/strict";
import {Database} from "bun:sqlite";

const transcripts=[];
for (const [port,home,file,lookup] of [
  [process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const headers={Authorization:"Bearer "+db.query(lookup).get().token};
  db.close();
  const url="http://127.0.0.1:"+port+"/api/db/impexp/uploads";
  const steps=[];
  const bytes=Buffer.from("id,name\n1,雪\n");
  for(const name of ["", "a".repeat(256), "a\tb", "empty.csv", "../input.csv"]) {
    const response=await fetch(url+"?"+new URLSearchParams({name}),{method:"PUT",headers,body:name==="empty.csv" ? "" : bytes});
    const payload=await response.json();
    if(name!=="../input.csv") {assert.equal(response.status,400);steps.push(payload);continue;}
    assert.equal(response.status,200);
    const {id,...rest}=payload.data;
    assert.match(id,/^[A-Za-z0-9_-]{22}$/);
    assert.deepEqual(rest,{name,size:bytes.length});
    steps.push(rest);
    for(let i=0;i<2;i++){
      const removed=await fetch(url+"/"+id,{method:"DELETE",headers});
      assert.equal(removed.status,200);
      steps.push(await removed.json());
    }
  }
  const preview=async(id,body)=>{
    const response=await fetch(url+"/"+id+"/preview",{method:"POST",headers,body:JSON.stringify(body)});
    return [response.status,await response.json()];
  };
  for(const [body,request,expected] of [
    ['sep=;\r\na;a;\r\n1;"";\r\nbad;row\r\n',{format:"csv"},[["1","",null]]],
    ['x|y\na|"a\nb"\n',{format:"csv",columns:[{src:"y",dst:"renamed"}]},[["a\nb"]]],
    ['[{"n":9007199254740993,"obj":{ "x": true }},false,{"b":null}]',{format:"json"},[["9007199254740993",'{ "x": true }',null],[null,null,null]]],
    ['{"rows":{"x":{"v":false}}}',{format:"json",options:{json:{rootField:"rows",style:"object"}}},[[false,"x"]]],
    [Buffer.from('\ufeff{"v":"雪"}\n{"v":2}\n',"utf16le"),{format:"jsonl"},[["雪"],["2"]]],
    ['a\n'+Array.from({length:120},(_,i)=>i).join("\n"),{format:"csv"},Array.from({length:100},(_,i)=>[String(i)])],
  ]){
    const uploaded=await fetch(url+"?name=preview",{method:"PUT",headers,body});
    const {data:{id}}=await uploaded.json();
    const [status,result]=await preview(id,request);
    assert.equal(status,200);
    assert.deepEqual(result.data.rows,expected);
    steps.push(result);
    await fetch(url+"/"+id,{method:"DELETE",headers});
    const gone=await preview(id,request);
    assert.equal(gone[0],404);
    steps.push(gone);
  }
  for(const request of [null,{}, {format:"xml"}, {format:"csv",options:{csv:{header:1}}}, {format:"json",columns:[{src:"v",dst:"v",skip:true}]}]){
    const refusal=await preview("gone",request);
    assert.equal(refusal[0],400);
    steps.push(refusal);
  }
  transcripts.push(steps);
}
assert.deepEqual(...transcripts);
console.log("PASS upload, removal, CSV/JSON/JSON Lines previews, mapping and refusals");
