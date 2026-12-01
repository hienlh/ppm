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
}
