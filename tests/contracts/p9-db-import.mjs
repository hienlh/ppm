import assert from "node:assert/strict";
import { Database } from "bun:sqlite";

async function exercise(port,home,file,auth) {
  assert(home.startsWith("/scratch/"));
  const store=new Database(home+"/"+file,{readonly:true});
  const {token}=store.query(auth).get();
  store.close();
  const request=async(method,path,body)=>{
    const response=await fetch("http://127.0.0.1:"+port+"/api/db/connections"+path,{
      method,headers:{"content-type":"application/json",Authorization:"Bearer "+token},body:JSON.stringify(body),
    });
    return [response.status,await response.json()];
  };
  const types=["postgres","mysql","sqlite"];
  const configs=['null','17','"name"','false','["a","b"]','{}','{"type":"sqlite"}','{"type":"sqlite","path":"/scratch/demo.sqlite","extra":1}'];
  const entries=types.flatMap(type=>configs.map((connection_config,i)=>({type,name:type+i,connection_config})));
  const [,imported]=await request("POST","/import",{connections:entries});
  const withoutDates=({created_at,updated_at,...other})=>other;
  const listed=imported.data.connections.map(withoutDates);
  const [,list]=await request("GET","");
  assert.deepEqual(list.data.map(withoutDates),listed);
  const configsRead=[];
  for(const c of listed) {
    const [,one]=await request("GET","/"+c.id);
    assert.deepEqual(withoutDates(one.data),c);
    configsRead.push([c.name,await request("GET","/"+c.id+"/config")]);
  }
  const [,exported]=await request("POST","/export",{ppmPassword:token});
  const patterns=["(?=prod)prod","(?<!tmp)db","(?<word>db)\\k<word>","(test)\\1","[^]","\\q","a{","(",")","[","*","[z-a]","a{2,1}","(?z)","(?<1>x)","(?<n>a)(?<n>b)","\\","{2}"];
  for(const [i,pattern] of patterns.entries()) {
    let message;
    try { new RegExp(pattern,"i"); } catch(e) { message=e.message; }
    const [status,res]=await request("POST","",{type:"postgres",name:"Filter "+i,connectionConfig:{connectionString:"postgres://user@localhost/fixture",allowedDatabasesRegex:pattern}});
    if(message) {
      assert.equal(status,400,pattern);
      assert.equal(res.error,"Allowed databases regular expression: "+message,pattern);
    } else {
      assert.equal(status,201,pattern);
      assert.equal(res.data.allowed_databases_regex,pattern);
    }
  }
  return {errors:imported.data.errors,listed,configsRead,exported:exported.data.connections};
}

const ts=await exercise(process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'");
const rs=await exercise(process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth");
assert.equal(ts.listed.length,24);
assert.deepEqual(rs,ts);
console.log("PASS imported connection configurations: listing, editable config, errors and export for 24 saved rows; 18 JavaScript database filters");
