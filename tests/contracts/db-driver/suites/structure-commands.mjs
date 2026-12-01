export default async function(ctx) {
  await ctx.connect("rw",{name:"Table commands",readonly:false});
  await ctx.connect("ro",{name:"Read only",readonly:true});
  const run=(label,action,change,expect,extra={})=>ctx.step(label,"POST","/api/db/connections/{rw}/structure/"+action,{change,...extra},{expect});
  const truncate={kind:"truncate-table",table:"numbers"};
  await run("truncate preview","preview",truncate,200);
  await run("refuse stale script","apply",truncate,409,{sql:"SELECT 1"});
  await ctx.dbCheck("original row count","SELECT count(*) AS n FROM numbers");
  await run("truncate apply","apply",truncate,200);
  await ctx.dbCheck("truncated row count","SELECT count(*) AS n FROM numbers");
  const rename={kind:"rename-table",table:"numbers",newName:"numbers renamed"};
  await run("rename preview","preview",rename,200);
  await run("reject occupied name","apply",{...rename,newName:"authors"},409);
  await run("rename apply","apply",rename,200);
  await run("drop preview","preview",{kind:"drop-table",table:"numbers renamed"},200);
  await run("drop apply","apply",{kind:"drop-table",table:"numbers renamed"},200);
  await run("refuse missing table","apply",{kind:"drop-table",table:"numbers renamed"},404);
  await run("drop referenced table","preview",{kind:"drop-table",table:"authors"},ctx.engine==="sqlite"?400:200);
  await run("foreign key refuses truncate","apply",{kind:"truncate-table",table:"authors"},400);
  await ctx.dbCheck("referenced rows survived","SELECT count(*) AS n FROM authors");
  for(const action of ["apply","preview"]){
    await ctx.step("readonly "+action,"POST","/api/db/connections/{ro}/structure/"+action,{change:{kind:"truncate-table",table:"authors"}},{expect:403});
  }
}
