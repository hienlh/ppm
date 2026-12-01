import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {inflateRawSync} from "node:zlib";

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
  for(const [format,source] of [
    ["json",JSON.stringify(Array.from({length:1100},(_,i)=>i===100?{n:i,late:true}:i===1000?{beyond:true}:{n:i}))],
    ["jsonl",Array.from({length:1100},(_,i)=>JSON.stringify(i===100?{n:i,late:true}:i===1000?{beyond:true}:{n:i})).join("\n")],
  ]){
    const uploaded=await fetch(url+"?name=late",{method:"PUT",headers,body:source});
    const {data:{id}}=await uploaded.json();
    const [status,result]=await preview(id,{format});
    assert.equal(status,200);
    assert.deepEqual(result.data.columns,["n","late"]);
    assert.equal(result.data.rows.length,100);
    assert(result.data.rows.every(row=>row[1]===null));
    steps.push(result);
    await fetch(url+"/"+id,{method:"DELETE",headers});
  }
  for(const [source,request] of [
    ['a,b\n"unfinished',{format:"csv"}],
    ['[{"a":1}',{format:"json"}],
    ['[{"a":"cut',{format:"json"}],
    ['[{},]',{format:"json"}],
    ['[]{}',{format:"json"}],
    ['{"other":[1,2]}',{format:"json",options:{json:{rootField:"rows"}}}],
    [Buffer.from([0xff,0x12,0x80]),{format:"csv"}],
    [Buffer.from([0xff,0xfe,0x00,0xd8]),{format:"jsonl"}],
  ]){
    const uploaded=await fetch(url+"?name=malformed",{method:"PUT",headers,body:source});
    const {data:{id}}=await uploaded.json();
    const refused=await preview(id,request);
    assert.equal(refused[0],400);
    steps.push(refused);
    await fetch(url+"/"+id,{method:"DELETE",headers});
  }
  for(const request of [null,{}, {format:"xml"}, {format:"csv",options:{csv:{header:1}}}, {format:"json",columns:[{src:"v",dst:"v",skip:true}]}]){
    const refusal=await preview("gone",request);
    assert.equal(refusal[0],400);
    steps.push(refusal);
  }
  const library = "/tmp/import-" + port + ".sqlite";
  const seed = new Database(library,{create:true});
  seed.exec("CREATE TABLE initial(x)");
  seed.close();
  const address = "http://127.0.0.1:"+port+"/api/db";
  const request = async (path,method="GET",body) => {
    const r=await fetch(address+path,{headers,method,body:JSON.stringify(body)});
    return [r.status,await r.json()];
  };
  const uploaded = await fetch(url+"?name=people.csv",{method:"PUT",headers,body:"id,name\n1,Ada\n2,An\n"});
  const upload=(await uploaded.json()).data.id;
  for(const [action,count] of [["createTable",2],["appendData",4],["truncate",2],["dropCreateTable",2]]){
    const [code,start]=await request("/connections/file/impexp/import?path="+library,"POST",{
      format:"csv",files:[{upload,action,source:"people.csv",target:"people"}]
    });
    assert.equal(code,200,JSON.stringify(start));
    const route="/impexp/jobs/"+start.data.jobId;
    let state;
    for(let poll=0;poll<200;poll++){
      state=(await request(route))[1].data;
      if(state.state!=="running")break;
      await Bun.sleep(25);
    }
    assert.equal(state.state,"done",JSON.stringify(state));
    const view=data=>({...data,id:"job",startedAt:"time",endedAt:"time",messages:data.messages.map(m=>({...m,time:"time"}))});
    steps.push(view(state));
    assert.deepEqual(view((await request(route+"/stop","POST"))[1].data),view(state));
    assert.deepEqual((await request(route+"?since=2"))[1].data.messages,state.messages.slice(2));
    const missing=await request(route+"/download","POST",{name:"absent"});
    assert.equal(missing[0],404);
    steps.push(missing);
    const inspect=new Database(library,{readonly:true});
    const rows=inspect.query("SELECT id,name FROM people ORDER BY id,name").all();
    inspect.close();
    assert.equal(rows.length,count);
    steps.push(rows);
  }
  for(const format of ["csv","json","jsonl","sql","xml"]){
    const name="people."+format;
    const [status,result]=await request("/connections/file/impexp/export?path="+library,"POST",{
      format,source:{type:"database",tables:[{name:"people",target:name,columns:[{src:"name",dst:"person"}]}]}
    });
    assert.equal(status,200,JSON.stringify(result));
    const route="/impexp/jobs/"+result.data.jobId;
    let state;
    for(let poll=0;poll<200;poll++){
      state=(await request(route))[1].data;
      if(state.state!=="running")break;
      await Bun.sleep(25);
    }
    assert.equal(state.state,"done",JSON.stringify(state));
    assert.equal(state.items[0].rowsWritten,2);
    steps.push({...state,id:"job",startedAt:"time",endedAt:"time",messages:state.messages.map(m=>({...m,time:"time"}))});
    const [issued,ticket]=await request(route+"/download","POST",{name});
    assert.equal(issued,200);
    assert.equal(ticket.data.fileName,name);
    const link=address+"/grid-export/"+ticket.data.ticket;
    const file=await fetch(link);
    assert.equal(file.status,200);
    steps.push([file.headers.get("content-type"),file.headers.get("content-disposition"),await file.text()]);
    assert.equal((await fetch(link)).status,401);
    assert.equal((await fetch(link,{headers})).status,404);
  }
  for(const format of ["json","jsonl"]){
    const table="from_"+format;
    const data=Array.from({length:1003},(_,i)=>({id:i,active:i%2===0,meta:{n:i},...(i===100?{afterPreview:"present"}:{})}));
    const upload=await fetch(url+"?name=entries."+format,{method:"PUT",headers,body:format==="json"?JSON.stringify(data):data.map(v=>JSON.stringify(v)).join("\n")});
    const uploaded=(await upload.json()).data.id;
    const [code,start]=await request("/connections/file/impexp/import?path="+library,"POST",{format,files:[{upload:uploaded,action:"createTable",target:table}]});
    assert.equal(code,200,JSON.stringify(start));
    let state;
    for(let i=0;i<400;i++){
      state=(await request("/impexp/jobs/"+start.data.jobId))[1].data;
      if(state.state!=="running")break;
      await Bun.sleep(25);
    }
    assert.equal(state.state,"done",JSON.stringify(state));
    assert.equal(state.items[0].rowsWritten,1003);
    const db=new Database(library,{readonly:true});
    steps.push(db.query("SELECT * FROM "+table+" WHERE id IN ('100','1002') ORDER BY id").all());
    db.close();
    steps.push(state.items,state.messages.map(m=>m.text));
  }
  const archive=await request("/connections/file/impexp/export?path="+library,"POST",{
    format:"csv",zip:{name:"writers"},source:{type:"database",tables:[{name:"people",target:"people.csv"},{name:"initial",target:"empty.csv"}]}
  });
  assert.equal(archive[0],200);
  const job="/impexp/jobs/"+archive[1].data.jobId;
  let state;
  for(let i=0;i<200;i++){
    state=(await request(job))[1].data;
    if(state.state!=="running")break;
    await Bun.sleep(25);
  }
  assert.equal(state.state,"done",JSON.stringify(state));
  assert.deepEqual(state.files.map(f=>f.name),["writers.zip"]);
  const ticket=(await request(job+"/download","POST",{name:"writers.zip"}))[1].data.ticket;
  const download=await fetch(address+"/grid-export/"+ticket);
  assert.equal(download.headers.get("content-type"),"application/zip");
  const zip=Buffer.from(await download.arrayBuffer());
  assert.equal(zip.length,state.files[0].size);
  const end=zip.lastIndexOf(Buffer.from([0x50,0x4b,5,6]));
  assert.equal(zip.readUInt16LE(end+10),2);
  let at=zip.readUInt32LE(end+16);
  const entries=[];
  for(let i=0;i<2;i++){
    assert.equal(zip.readUInt32LE(at),0x02014b50);
    const size=zip.readUInt32LE(at+20),length=zip.readUInt16LE(at+28),offset=zip.readUInt32LE(at+42);
    const start=offset+30+zip.readUInt16LE(offset+26)+zip.readUInt16LE(offset+28);
    const raw=zip.subarray(start,start+size);
    const content=zip.readUInt16LE(at+10)===8?inflateRawSync(raw):raw;
    entries.push([zip.toString("utf8",at+46,at+46+length),content.toString()]);
    at+=46+length+zip.readUInt16LE(at+30)+zip.readUInt16LE(at+32);
  }
  assert.deepEqual(entries,[["people.csv","id,name\n1,Ada\n2,An\n"],["empty.csv","x\n"]]);
  steps.push(entries);
  transcripts.push(steps);
}
assert.deepEqual(...transcripts);
console.log("PASS uploads, previews, CSV imports, table exports, progress and one-use downloads");
