import assert from "node:assert/strict";

export default async function(ctx) {
  await ctx.connect("catalog",{readonly:true});
  for(const [format,query,options] of [...["csv","json","jsonl","sql","xml"].map(f=>[f,false]),["json",true],["sql",true],
    ["csv",true,{csv:{header:false,quoted:true,bom:true,delimiter:";",recordDelimiter:"\r\n",booleanFormat:"1_0"}}],
    ["json",true,{json:{style:"object",keyField:"n",rootField:"authors"}}],
    ["xml",false,{xml:{rootElement:"all writers",itemElement:"a writer"}}]]){
    const name="writers."+format;
    const body={format,source:query
      ? {type:"query",sql:"SELECT id AS n, name AS n FROM authors ORDER BY id;",target:name}
      : {type:"database",tables:[{name:"authors",target:name,columns:[{src:"name",dst:"writer"}]}]}};
    if(options)body.options=options;
    const results=await Promise.all(ctx.sides.map(async side=>{
      const http=(method,path,body)=>ctx.http(side.name,method,path,body);
      const created=await http("POST","/api/db/connections/{catalog}/impexp/export",body);
      assert.equal(created.status,200,JSON.stringify(created));
      const route="/api/db/impexp/jobs/"+created.body.data.jobId;
      let data;
      for(let i=0;i<200;i++){
        data=(await http("GET",route)).body.data;
        if(data.state!=="running")break;
        await Bun.sleep(25);
      }
      assert.equal(data.state,"done",JSON.stringify(data));
      assert.equal(data.items[0].rowsWritten,3);
      const ticket=await http("POST",route+"/download",{name});
      const result=await http("GET","/api/db/grid-export/"+ticket.ticket);
      assert.equal(result.status,200);
      const spent=await http("GET","/api/db/grid-export/"+ticket.ticket);
      assert.equal(spent.status,404);
      return {data:{...data,id:"job",startedAt:"time",endedAt:"time",messages:data.messages.map(m=>({...m,time:"time"}))},download:result,spent};
    }));
    ctx.record((query?"query":"table")+" export job and download "+format+(options?" custom":""),body,...results);
  }
  for(const [sql,expect] of [["SELECT 1; SELECT 2",400],["DELETE FROM authors",403]]){
    await ctx.step("refuse "+sql,"POST","/api/db/connections/{catalog}/impexp/export",{format:"json",source:{type:"query",sql,target:"query.json"}},{expect});
  }
}
