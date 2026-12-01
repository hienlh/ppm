// Run only on the fixture's seeded database, including the separate SQLite file door.
export default async function(ctx) {
  const {step,engine}=ctx;
  await ctx.connect("rw",{name:"DDL fixture",readonly:false});
  await ctx.connect("ro",{name:"Read-only DDL fixture",readonly:true});
  for(const owner of engine==="sqlite"?["rw","file"]:["rw"]) {
    const file=owner==="file";
    const base="/api/db/connections/"+(file?"file":"{rw}");
    const path=file?"?path=%FILE%":"";
    const run=(verb,label,body,expect)=>step(owner+" "+verb+" "+label,"POST",base+"/structure/"+verb+path,body,{expect});
    const name="ddl_sample_"+owner;
    const current={name,columns:[{id:"one",name:"seq",type:"INTEGER"},{id:"two",name:"note",type:"TEXT"}]};
    const create={kind:"create",current};
    await run("preview","new table",{change:create},200);
    await run("apply","stale script",{change:create,sql:"SELECT 1"},409);
    await run("apply","new table",{change:create},200);
    await run("preview","name taken",{change:create},409);
    const change=(kind,extra={})=>({change:{kind,table:name,...extra}});
    await run("preview","missing table",change("drop-table",{table:name+"_missing"}),404);
    await run("preview","missing column",change("drop-column",{column:"absent"}),404);
    await run("preview","rename column",change("rename-column",{column:"note",newName:"text value"}),200);
    await run("apply","rename column",change("rename-column",{column:"note",newName:"text value"}),200);
    await step(owner+" insert","POST",base+"/query"+path,{sql:"INSERT INTO "+name+" (seq) VALUES (7)"},{expect:200});
    const backup=name+"_copy";
    await run("preview","backup",change("backup-table",{newName:backup}),200);
    await run("apply","backup",change("backup-table",{newName:backup}),200);
    await run("preview","truncate",change("truncate-table"),200);
    await run("apply","truncate",change("truncate-table"),200);
    await step(owner+" original count","POST",base+"/query"+path,{sql:"SELECT count(*) AS n FROM "+name},{expect:200});
    await step(owner+" backup data","POST",base+"/query"+path,{sql:"SELECT seq FROM "+backup},{expect:200});
    await run("apply","rename table",change("rename-table",{newName:name+"_renamed"}),200);
    for(const table of [name+"_renamed",backup]){
      await run("preview","drop "+table,change("drop-table",{table}),200);
      await run("apply","drop "+table,change("drop-table",{table}),200);
    }
  }
  for(const action of ["preview","apply"]){
    await step("readonly "+action,"POST","/api/db/connections/{ro}/structure/"+action,{change:{kind:"truncate-table",table:"numbers"}},{expect:403});
    await step("unknown connection "+action,"POST","/api/db/connections/99999/structure/"+action,{},{expect:404});
    await step("invalid change "+action,"POST","/api/db/connections/{rw}/structure/"+action,{change:{kind:"unknown"}},{expect:400});
  }
}
