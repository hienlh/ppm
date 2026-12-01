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
    const structure=await step(owner+" live model","GET",base+"/structure"+(path?path+"&":"?")+"table="+name,undefined,{expect:200});
    const live=(structure.ts??structure.rs).body.data;
    const initial={name,schema:live.schema==="<db>"?"%DB%":live.schema,engine:live.engine??null,columns:live.columns.map(c=>({
      id:"c:"+c.name,name:c.name,type:c.type,notNull:!c.nullable,autoIncrement:c.autoIncrement,
      defaultValue:c.defaultValue,comment:c.comment,collation:c.collation??null,
    }))};
    const added={...initial,columns:[...initial.columns,{id:"new",name:"extra",type:"INTEGER"}]};
    const edit=(current)=>({change:{kind:"alter",base:initial,current}});
    const index={id:"new-index",name:"ix_"+name,columns:[{columnId:"c:seq",expression:null,descending:true}],unique:false,method:null,where:null};
    const indexed={...initial,indexes:[index]};
    await run("preview","add secondary index",edit(indexed),200);
    await run("apply","add secondary index",edit(indexed),200);
    const indexedBase={...initial,indexes:[{...index,id:"ix:"+index.name}]};
    await run("apply","remove secondary index",{change:{kind:"alter",base:indexedBase,current:initial}},200);
    await run("preview","unchanged model",edit(initial),200);
    await run("preview","add column from live model",edit(added),200);
    await run("apply","add column from live model",edit(added),200);
    await run("apply","reject stale base model",edit(added),409);
    await run("apply","remove extra column",change("drop-column",{column:"extra"}),200);
    if(engine==="sqlite"){
      await step(owner+" row before rebuild","POST",base+"/query"+path,{sql:"INSERT INTO "+name+" (rowid,seq,note) VALUES (51,42,'kept')"},{expect:200});
      const modified={...initial,columns:initial.columns.map(c=>c.name==="seq"?{...c,type:"TEXT"}:c)};
      const rebuild=edit(modified);
      await step(owner+" view before rebuild","POST",base+"/query"+path,{sql:"CREATE VIEW "+name+"_v AS SELECT note FROM "+name},{expect:200});
      const breaking={...modified,columns:modified.columns.slice(0,1)};
      await run("apply","rebuild rolls back broken view",{...edit(breaking),allowRecreate:true},400);
      await step(owner+" view survives failed rebuild","POST",base+"/query"+path,{sql:"SELECT note FROM "+name+"_v"},{expect:200});
      await run("preview","rebuild column type",rebuild,200);
      await run("apply","rebuild requires confirmation",rebuild,400);
      await run("apply","confirmed rebuild",{...rebuild,allowRecreate:true},200);
      await step(owner+" copied rowid and converted value","POST",base+"/query"+path,{sql:"SELECT rowid,seq,typeof(seq),note FROM "+name},{expect:200});
      await run("apply","restore original type",{change:{kind:"alter",base:modified,current:initial},allowRecreate:true},200);
      await step(owner+" remove fixture view","POST",base+"/query"+path,{sql:"DROP VIEW "+name+"_v"},{expect:200});
      await step(owner+" clear rebuild fixture row","POST",base+"/query"+path,{sql:"DELETE FROM "+name+" WHERE rowid=51"},{expect:200});
    }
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
