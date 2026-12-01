import assert from "node:assert/strict";

export default async function(ctx) {
  await ctx.connect("catalog",{readonly:false});
  for (const [format,source] of [
    ["csv","id,name\n1,Ada\n2,An\n"],
    ["json",'[{"id":1,"name":"Ada"},{"id":2,"name":"An"}]'],
    ["jsonl",'{"id":1,"name":"Ada"}\n{"id":2,"name":"An"}\n'],
  ]) {
    const target = "imported_"+format;
    for (const action of ["createTable","appendData","truncate","dropCreateTable"]) {
      const answers = await Promise.all(ctx.sides.map(async side => {
        const http = (method,path,body,options) => ctx.http(side.name,method,path,body,options);
        const file = await http("PUT","/api/db/impexp/uploads?name=input."+format,source,{rawBody:true});
        const made = await http("POST","/api/db/connections/{catalog}/impexp/import",{
          format,files:[{upload:file.body.data.id,source:"input."+format,action,target}]
        });
        assert.equal(made.status,200,JSON.stringify(made));
        let data;
        for(let i=0;i<200;i++){
          data=(await http("GET","/api/db/impexp/jobs/"+made.body.data.jobId)).body.data;
          if(data.state!=="running")break;
          await Bun.sleep(25);
        }
        assert.equal(data.state,"done",JSON.stringify(data));
        assert.equal(data.items[0].rowsWritten,2);
        return {...data,id:"job",startedAt:"time",endedAt:"time",messages:data.messages.map(m=>({...m,time:"time"}))};
      }));
      ctx.record(format+" "+action,{format,target,action},...answers);
      await ctx.dbCheck(format+" "+action+" stored rows","SELECT id,name FROM "+target+" ORDER BY id,name");
    }
  }
  for (const cancel of [false,true]) {
    const label = cancel ? "cancel running import" : "roll back a duplicate primary key";
    const input = cancel
      ? "n,label\n"+Array.from({length:80000},(_,n)=>(2001+n)+",fixture").join("\n")
      : "n,label\n2001,new\n1,duplicate\n";
    const answers = await Promise.all(ctx.sides.map(async side => {
      const http = (method,path,body,options) => ctx.http(side.name,method,path,body,options);
      const file = await http("PUT","/api/db/impexp/uploads?name=rows.csv",input,{rawBody:true});
      const made = await http("POST","/api/db/connections/{catalog}/impexp/import",{
        format:"csv",files:[{upload:file.body.data.id,source:"rows.csv",action:"appendData",target:"numbers"}]
      });
      assert.equal(made.status,200,JSON.stringify(made));
      const route = "/api/db/impexp/jobs/"+made.body.data.jobId;
      if(cancel) assert.equal((await http("POST",route+"/stop")).status,200);
      let data;
      for(let i=0;i<400;i++){
        data=(await http("GET",route)).body.data;
        if(data.state!=="running") break;
        await Bun.sleep(25);
      }
      assert.equal(data.state,cancel?"stopped":"error",JSON.stringify(data));
      assert.equal(data.items[0].rowsWritten,0);
      if(cancel) {
        const n=data.items[0].rowsRead.toLocaleString("en-US");
        assert.ok(data.messages.some(m=>m.text==="rows.csv: stopped after "+n+" rows; none of them were kept"),JSON.stringify(data));
        return {state:data.state,itemState:data.items[0].state,rowsWritten:data.items[0].rowsWritten};
      }
      return {items:data.items,messages:data.messages.map(m=>m.text)};
    }));
    ctx.record(label,{target:"numbers"},...answers);
    await ctx.dbCheck(label+" preserves existing rows","SELECT COUNT(*) AS n, MAX(n) AS last FROM numbers");
  }
}
