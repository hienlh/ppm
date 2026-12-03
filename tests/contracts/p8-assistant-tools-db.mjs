// Paired contract for the Assistant's database tools (db_list_connections, db_query, db_connection_save,
// db_connection_delete, db_connection_test) against the pinned TypeScript reference (b22b8718).
// Docker-free: uses local SQLite files + unreachable fake server URLs (127.0.0.1:1).
// Regression assertions, each also compared step by step with the reference:
//  - db_list_connections hides ai_access=0 connections with exact note and never leaks file paths/credentials;
//  - db_query runs proven SELECTs unasked on the readonly path, refuses ai_access=0, refuses writes on readonly
//    connections before asking, asks for writes on writable connections, captures oldRows in the same tx for
//    plain UPDATE/DELETE (and notes when uncapturable), re-checks ai_access/readonly after approval, and writes
//    agent audit rows to query-audit.db;
//  - NEGATIVE CHECK 1 (Full mode): writes STILL ask in Full mode when the connection is not in
//    db_write_connections; listing it lets db_query run unasked while db_connection_save editing that listed id
//    STILL asks a card;
//  - NEGATIVE CHECK 2 (ai_access=0): refused without a card on db_query, db_connection_save (edit),
//    db_connection_delete, and db_connection_test;
//  - db_connection_save refuses passwords in URLs, refuses protected/private SQLite paths and symlinks, refuses
//    pointing a connection with a saved password at another server/login, re-checks staleness after approval;
//  - db_connection_test runs unasked, refuses ask-password connections with no login, reports host, and caps at
//    10 tests per minute per chat.
import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {mkdirSync,symlinkSync,writeFileSync} from "node:fs";
import {assertNoCard,runPaired} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const P=H+"/db-proj";

function seedSqlite(path){
  const db=new Database(path);
  db.exec("DROP TABLE IF EXISTS items; CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT NOT NULL, price INTEGER NOT NULL);");
  db.exec("INSERT INTO items(id,name,price) VALUES (1,'apple',10),(2,'banana',20),(3,'cherry',30);");
  db.close();
}

function readItems(path){
  const db=new Database(path,{readonly:true});
  const rows=db.query("SELECT id,name,price FROM items ORDER BY id").all();
  db.close();
  return rows;
}

function readAuditSummary(ppmDir){
  const db=new Database(ppmDir+"/query-audit.db",{readonly:true});
  const rows=db.query("SELECT connection_name,db_type,source,actor,operation,status FROM query_log ORDER BY id").all();
  db.close();
  return rows;
}

await runPaired("Assistant database tools",async kit=>{
  const {call,rec,mode,turn,tool,refusals}=kit;
  const ppmDir=kit.label==="rust"?process.env.PPM_RS_HOME:process.env.PPM_HOME;
  const workDir=P+"/"+kit.label;
  mkdirSync(workDir,{recursive:true});
  mkdirSync(H+"/.ssh",{recursive:true});
  mkdirSync(H+"/.config/browser",{recursive:true});

  const shopDb=workDir+"/shop.db";
  const otherDb=workDir+"/other.db";
  const ppmInner=ppmDir+"/inner.db";
  const sshDb=H+"/.ssh/secret.db";
  const browserDb=H+"/.config/browser/cookies.sqlite";
  const linkToPpm=workDir+"/link-ppm.db";
  const linkToSsh=workDir+"/link-ssh.db";

  seedSqlite(shopDb);
  seedSqlite(otherDb);
  seedSqlite(ppmInner);
  seedSqlite(sshDb);
  seedSqlite(browserDb);
  try{symlinkSync(ppmInner,linkToPpm);}catch{}
  try{symlinkSync(sshDb,linkToSsh);}catch{}
  writeFileSync(workDir+"/not-a-dir","x");

  // Register project so projectRoots is populated cleanly.
  assert.equal((await call("POST","/api/projects",{path:workDir,name:"dbapp"}))[0],201);
  assert.equal(await mode("ask"),200);

  const listApi=async()=>((await call("GET","/api/db/connections"))[1].data??[]).map(c=>({
    name:c.name,type:c.type,group_name:c.group_name??null,color:c.color??null,readonly:c.readonly,ai_access:c.ai_access,password_mode:c.password_mode??"save",
  }));

  // 1. Empty db_list_connections.
  const emptyList=await turn(tool("db_list_connections",{}));
  assertNoCard(emptyList,"db_list_connections empty");
  rec("list: empty",emptyList);

  // Seed connections via API: shop-ro (readonly=1, ai=1), shop-rw (readonly=0, ai=1), hidden-db (readonly=0, ai=0).
  const [stRo,rRo]=await call("POST","/api/db/connections",{type:"sqlite",name:"shop-ro",connectionConfig:{type:"sqlite",path:shopDb},groupName:"Prod",readonly:true,aiAccess:true});
  assert.equal(stRo,201);
  const [stRw,rRw]=await call("POST","/api/db/connections",{type:"sqlite",name:"shop-rw",connectionConfig:{type:"sqlite",path:shopDb},groupName:"Dev",readonly:false,aiAccess:true});
  assert.equal(stRw,201);
  const [stHid,rHid]=await call("POST","/api/db/connections",{type:"sqlite",name:"hidden-db",connectionConfig:{type:"sqlite",path:shopDb},readonly:false,aiAccess:false});
  assert.equal(stHid,201);
  const roId=rRo.data.id, rwId=rRw.data.id, hidId=rHid.data.id;

  // 2. db_list_connections hides ai_access=0 and leaks no paths.
  const listed=await turn(tool("db_list_connections",{}));
  assertNoCard(listed,"db_list_connections");
  assert.ok(!listed.results[0].includes(shopDb),"list must not leak SQLite file path");
  assert.ok(!listed.results[0].includes("hidden-db"),"list must hide ai_access=0 connection");
  rec("list: with hidden",listed);

  // 3. db_query: proven SELECT runs unasked on both readonly and writable connections; long cells clip at 500 chars.
  const qRead=await turn(tool("db_query",{connectionId:"shop-ro",sql:"SELECT id, name, price FROM items ORDER BY id"}));
  assertNoCard(qRead,"proven SELECT on ro");
  rec("query: proven read on ro",qRead);

  const longLit="x".repeat(520);
  const qClip=await turn(tool("db_query",{connectionId:rwId,sql:`SELECT '${longLit}' AS big`}));
  assertNoCard(qClip,"proven SELECT clip");
  rec("query: long cell clipped",qClip);

  // 4. db_query refusals without a card: unknown, blank sql, ai_access=0 (by name & id), write on readonly connection.
  await refusals("query: refused without card","db_query",[
    ["unknown conn",{connectionId:"nope",sql:"SELECT 1"}],
    ["blank sql",{connectionId:"shop-ro",sql:"   "}],
    ["hidden by name (ai_access=0)",{connectionId:"hidden-db",sql:"SELECT 1"}],
    ["hidden by id (ai_access=0)",{connectionId:hidId,sql:"SELECT 1"}],
    ["write on readonly conn",{connectionId:"shop-ro",sql:"UPDATE items SET price = 99 WHERE id = 1"}],
  ],async()=>readItems(shopDb));

  // 5. db_query write on writable connection in Ask mode: deny, allow UPDATE (oldRows), allow DELETE (oldRows), allow uncapturable UPDATE.
  const qDeny=await turn(tool("db_query",{connectionId:"shop-rw",sql:"UPDATE items SET price = 99 WHERE id = 1"}),()=>false);
  assert.equal(qDeny.cards.length,1);
  assert.deepEqual(qDeny.cards[0].input,{connection:"shop-rw",sql:"UPDATE items SET price = 99 WHERE id = 1"});
  rec("query: write denied",qDeny);
  rec("query: items after deny",readItems(shopDb));

  const qUpd=await turn(tool("db_query",{connectionId:"shop-rw",sql:"UPDATE items SET price = 15 WHERE id = 1"}),()=>true);
  assert.equal(qUpd.cards.length,1);
  rec("query: write update with oldRows",qUpd);
  rec("query: items after update",readItems(shopDb));

  const qDel=await turn(tool("db_query",{connectionId:"shop-rw",sql:"DELETE FROM items WHERE id = 3"}),()=>true);
  assert.equal(qDel.cards.length,1);
  rec("query: write delete with oldRows",qDel);
  rec("query: items after delete",readItems(shopDb));

  const qNoCap=await turn(tool("db_query",{connectionId:"shop-rw",sql:"UPDATE items SET price = 25 WHERE id = 2 AND random() != 0"}),()=>true);
  assert.equal(qNoCap.cards.length,1);
  rec("query: write uncapturable oldRows",qNoCap);
  rec("query: items after uncapturable update",readItems(shopDb));

  // Post-approval staleness on db_query: made readonly while waiting, and ai_access turned off while waiting.
  const qMadeRo=await turn(tool("db_query",{connectionId:"shop-rw",sql:"UPDATE items SET price = 77 WHERE id = 1"}),async()=>{
    await call("PUT","/api/db/connections/"+rwId,{readonly:true});
    return true;
  });
  rec("query: made readonly while card waited",qMadeRo);
  assert.equal((await call("PUT","/api/db/connections/"+rwId,{readonly:false}))[0],200);

  const qMadeHidden=await turn(tool("db_query",{connectionId:"shop-rw",sql:"UPDATE items SET price = 88 WHERE id = 1"}),async()=>{
    await call("PUT","/api/db/connections/"+rwId,{aiAccess:false});
    return true;
  });
  rec("query: hidden while card waited",qMadeHidden);
  assert.equal((await call("PUT","/api/db/connections/"+rwId,{aiAccess:true}))[0],200);
  rec("query: items unchanged after staleness",readItems(shopDb));

  // 6. NEGATIVE CHECK 1: Full mode hard limits for db_query & db_connection_save.
  assert.equal((await call("PUT","/api/assistant/settings",{permission_mode:"full",db_write_connections:[]}))[0],200);
  const fullUnlisted=await turn(tool("db_query",{connectionId:"shop-rw",sql:"UPDATE items SET price = 50 WHERE id = 1"}),()=>false);
  assert.equal(fullUnlisted.cards.length,1,"Full mode MUST still ask when connection is not in db_write_connections");
  rec("full: unlisted write still asks",fullUnlisted);
  rec("full: items after unlisted deny",readItems(shopDb));

  // Now allow shop-rw in db_write_connections: db_query write runs unasked, BUT db_connection_save on rwId STILL asks!
  assert.equal((await call("PUT","/api/assistant/settings",{permission_mode:"full",db_write_connections:[rwId]}))[0],200);
  const fullListed=await turn(tool("db_query",{connectionId:"shop-rw",sql:"UPDATE items SET price = 18 WHERE id = 1"}));
  assertNoCard(fullListed,"Full mode listed db_write_connections runs unasked");
  rec("full: listed write runs unasked",fullListed);
  rec("full: items after listed write",readItems(shopDb));

  const fullEditListed=await turn(tool("db_connection_save",{id:rwId,color:"#112233"}),()=>false);
  assert.equal(fullEditListed.cards.length,1,"Full mode MUST still ask when editing a connection in db_write_connections");
  rec("full: editing listed connection still asks",fullEditListed);

  assert.equal((await call("PUT","/api/assistant/settings",{permission_mode:"ask",db_write_connections:[]}))[0],200);

  // Verify audit log recorded agent queries identically.
  rec("query: audit log",readAuditSummary(ppmDir));

  // 7. db_connection_save / delete / test refusals without a card (including NEGATIVE CHECK 2: ai_access=0).
  await refusals("conn save: refused without card","db_connection_save",[
    ["no name",{type:"sqlite",file:otherDb}],
    ["duplicate name",{name:"shop-ro",type:"sqlite",file:otherDb}],
    ["bad type",{name:"bad",type:"oracle",url:"postgres://app@127.0.0.1/d"}],
    ["sqlite with url",{name:"bad",type:"sqlite",url:"postgres://app@127.0.0.1/d"}],
    ["sqlite with passwordMode",{name:"bad",type:"sqlite",file:otherDb,passwordMode:"ask"}],
    ["sqlite relative path",{name:"bad",type:"sqlite",file:"relative.db"}],
    ["sqlite missing file",{name:"bad",type:"sqlite",file:workDir+"/missing.db"}],
    ["sqlite inside ppm dir",{name:"bad",type:"sqlite",file:ppmInner}],
    ["sqlite symlink to ppm dir",{name:"bad",type:"sqlite",file:linkToPpm}],
    ["sqlite inside ~/.ssh",{name:"bad",type:"sqlite",file:sshDb}],
    ["sqlite symlink to ~/.ssh",{name:"bad",type:"sqlite",file:linkToSsh}],
    ["sqlite inside ~/.config/browser",{name:"bad",type:"sqlite",file:browserDb}],
    ["postgres with file",{name:"bad",type:"postgres",file:otherDb}],
    ["postgres url with password",{name:"bad",type:"postgres",url:"postgres://app:secret@127.0.0.1:5432/shop"}],
    ["postgres url with password param",{name:"bad",type:"postgres",url:"postgres://app@127.0.0.1:5432/shop?password=secret"}],
    ["postgres wrong scheme",{name:"bad",type:"postgres",url:"mysql://app@127.0.0.1:3306/shop"}],
    ["edit hidden connection (ai_access=0)",{id:hidId,name:"hijack"}],
    ["edit type mismatch",{id:roId,type:"postgres"}],
    ["edit nothing to change",{id:roId,name:"shop-ro"}],
  ],listApi);

  await refusals("conn delete: refused without card","db_connection_delete",[
    ["bad id",{id:"abc"}],
    ["missing id",{id:99999}],
    ["hidden connection (ai_access=0)",{id:hidId}],
  ],listApi);

  await refusals("conn test: refused without card","db_connection_test",[
    ["bad id",{id:"abc"}],
    ["missing id",{id:99999}],
    ["hidden connection (ai_access=0)",{id:hidId}],
  ],listApi);

  // 8. db_connection_save create SQLite + fake Postgres (save & ask).
  const createdSql=await turn(tool("db_connection_save",{name:"other-sql",type:"sqlite",file:otherDb,group:"Local",color:"#00AA88"}),()=>true);
  assert.equal(createdSql.cards.length,1);
  rec("conn save: create sqlite",createdSql);
  const otherId=JSON.parse(createdSql.results[0]).id;

  const createdPg=await turn(tool("db_connection_save",{name:"fake-pg",type:"postgres",url:"postgres://app@127.0.0.1:1/shop",group:"Remote"}),()=>true);
  assert.equal(createdPg.cards.length,1);
  rec("conn save: create postgres",createdPg);
  const pgId=JSON.parse(createdPg.results[0]).id;

  const createdAsk=await turn(tool("db_connection_save",{name:"ask-pg",type:"postgres",url:"postgres://app@127.0.0.1:1/shop",passwordMode:"ask"}),()=>true);
  assert.equal(createdAsk.cards.length,1);
  rec("conn save: create ask-password postgres",createdAsk);
  const askId=JSON.parse(createdAsk.results[0]).id;

  // 9. Saved-password endpoint-change guard: seed server conn with saved password via API.
  const [stSec,rSec]=await call("POST","/api/db/connections",{type:"postgres",name:"secret-pg",connectionConfig:{type:"postgres",connectionString:"postgres://app:hunter2@127.0.0.1:1/shop"},aiAccess:true});
  assert.equal(stSec,201);
  const secId=rSec.data.id;

  await refusals("conn edit: saved secret endpoint change refused","db_connection_save",[
    ["different host/port",{id:secId,url:"postgres://app@127.0.0.1:2/shop"}],
    ["different user",{id:secId,url:"postgres://other@127.0.0.1:1/shop"}],
  ],listApi);

  // Same server/user with a different database IS allowed and keeps the password.
  const editSameEp=await turn(tool("db_connection_save",{id:secId,url:"postgres://app@127.0.0.1:1/shop2"}),()=>true);
  assert.equal(editSameEp.cards.length,1);
  rec("conn edit: same endpoint different db allowed",editSameEp);
  const [,secCfg]=await call("GET","/api/db/connections/"+secId+"/config");
  assert.equal(secCfg.data.hasPassword,true,"saved password must be preserved on same-endpoint edit");

  // 10. Edit SQLite connection (rename + clear folder + color) and staleness check.
  const editedSql=await turn(tool("db_connection_save",{id:otherId,name:"other-renamed",group:null,color:"#334455"}),()=>true);
  assert.equal(editedSql.cards.length,1);
  rec("conn edit: sqlite rename and decor",editedSql);

  const editStale=await turn(tool("db_connection_save",{id:otherId,color:"#abcdef"}),async()=>{
    await call("PUT","/api/db/connections/"+otherId,{name:"other-moved"});
    return true;
  });
  rec("conn edit: stale while card waited",editStale);

  // 11. db_connection_test: SQLite ok=true, ask-password refused, unreachable server ok=false with host, rate limit 10/min.
  const testSql=await turn(tool("db_connection_test",{id:otherId}));
  assertNoCard(testSql,"db_connection_test sqlite");
  rec("conn test: sqlite ok",testSql);

  const testAsk=await turn(tool("db_connection_test",{id:askId}));
  assertNoCard(testAsk,"db_connection_test ask-password refused");
  rec("conn test: ask-password not logged in",testAsk);

  const testPg=await turn(tool("db_connection_test",{id:pgId}));
  assertNoCard(testPg,"db_connection_test unreachable postgres");
  const testPgParsed=JSON.parse(testPg.results[0]);
  assert.equal(testPgParsed.connection,"fake-pg");
  assert.equal(testPgParsed.type,"postgres");
  assert.equal(testPgParsed.ok,false);
  assert.equal(testPgParsed.host,"127.0.0.1:1");
  assert.ok(typeof testPgParsed.error==="string"&&testPgParsed.error.length>0,"unreachable test must include error text");
  rec("conn test: unreachable postgres shape",{connection:testPgParsed.connection,type:testPgParsed.type,ok:testPgParsed.ok,host:testPgParsed.host,hasError:testPgParsed.error.length>0});

  // Rate limit: 11 calls in one fresh chat — first 10 succeed, 11th is refused.
  const eleven=await turn("seq "+JSON.stringify(Array.from({length:11},()=>["db_connection_test",{id:otherId}])));
  assertNoCard(eleven,"db_connection_test rate limit");
  rec("conn test: 11th call rate limited",{count:eleven.results.length,tenth:eleven.results[9],eleventh:eleven.results[10]});

  // 12. db_connection_delete: deny, staleness, allow.
  const delDeny=await turn(tool("db_connection_delete",{id:pgId}),()=>false);
  assert.equal(delDeny.cards.length,1);
  rec("conn delete: deny",delDeny);

  const delStale=await turn(tool("db_connection_delete",{id:pgId}),async()=>{
    await call("PUT","/api/db/connections/"+pgId,{name:"fake-pg-renamed"});
    return true;
  });
  rec("conn delete: stale while card waited",delStale);

  const delOk=await turn(tool("db_connection_delete",{id:pgId}),()=>true);
  assert.equal(delOk.cards.length,1);
  rec("conn delete: allow",delOk);
  rec("connections at the end",await listApi());

  // 13. Documented deviation (Rust stricter than TS b22b8718): retargeting a connection under the same id/name/type
  // while a db_query or db_connection_delete card waits must refuse the stale approval without touching either DB
  // or deleting the edited connection.
  {
    const dispA=workDir+"/disp-a.db";
    const dispB=workDir+"/disp-b.db";
    seedSqlite(dispA);
    {
      const db=new Database(dispB);
      db.exec("DROP TABLE IF EXISTS items; CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT NOT NULL, price INTEGER NOT NULL);");
      db.exec("INSERT INTO items(id,name,price) VALUES (1,'replacement',999);");
      db.close();
    }
    const [stDisp,rDisp]=await call("POST","/api/db/connections",{type:"sqlite",name:"disp-rw",connectionConfig:{type:"sqlite",path:dispA},readonly:false,aiAccess:true});
    assert.equal(stDisp,201);
    const dispId=rDisp.data.id;

    // Retarget disp-rw from dispA -> dispB while the db_query write card waits.
    const retargetQuery=await turn(tool("db_query",{connectionId:dispId,sql:"UPDATE items SET price = 777 WHERE id = 1"}),async()=>{
      const [uSt]=await call("PUT","/api/db/connections/"+dispId,{connectionConfig:{type:"sqlite",path:dispB}});
      assert.equal(uSt,200);
      return true;
    });
    assert.equal(retargetQuery.cards.length,1);

    const itemsA=readItems(dispA);
    const itemsB=readItems(dispB);
    if(kit.label==="rust"){
      assert.ok(retargetQuery.results[0].includes("changed while the approval waited"),`rust: expected stale refusal, got ${retargetQuery.results[0]}`);
      assert.equal(itemsA[0].price,10,"rust: original DB must remain untouched");
      assert.equal(itemsB[0].price,999,"rust: replacement DB must NOT receive the stale write");
    } else {
      assert.equal(itemsA[0].price,10,"ts: original DB untouched");
      assert.equal(itemsB[0].price,777,"ts: executes stale approved write on replacement DB");
    }

    // Retarget disp-rw back from dispB -> dispA (same id, name, type) while the db_connection_delete card waits.
    const retargetDelete=await turn(tool("db_connection_delete",{id:dispId}),async()=>{
      const [uSt]=await call("PUT","/api/db/connections/"+dispId,{connectionConfig:{type:"sqlite",path:dispA}});
      assert.equal(uSt,200);
      return true;
    });
    assert.equal(retargetDelete.cards.length,1);
    const [,afterDelBody]=await call("GET","/api/db/connections");
    const surviving=afterDelBody.data.find((c)=>c.id===dispId);
    if(kit.label==="rust"){
      assert.ok(retargetDelete.results[0].includes("was renamed, changed or removed while the card waited"),`rust: expected stale delete refusal, got ${retargetDelete.results[0]}`);
      assert.ok(surviving,"rust: edited connection must survive stale delete");
      assert.equal(surviving.name,"disp-rw");
      assert.equal(surviving.server,dispA,"rust: surviving connection keeps its retargeted path");
    } else {
      assert.equal(surviving,undefined,"ts: deletes the edited connection when name and type stay unchanged");
    }
  }

  return kit.log;
},{
  // Normalize workDir (/db-proj/rust vs /db-proj/ts) and executionTimeMs inside tool output strings.
  scrub:(text,label)=>text
    .replaceAll(P+"/"+label,"<WORK>")
    .replace(/\\"executionTimeMs\\": \d+/g,'\\"executionTimeMs\\": 0')
    .replace(/"executionTimeMs":\d+/g,'"executionTimeMs":0'),
});
