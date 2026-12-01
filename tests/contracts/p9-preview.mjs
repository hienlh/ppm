import assert from "node:assert/strict";
import {mkdirSync,writeFileSync} from "node:fs";
import {Database} from "bun:sqlite";
const clients=[];
const printers=[];
const guests=[];
const owners=[];
const snapshotChecks=[];
const shells=[];
const canvases=[];
for(const [port,home,file,lookup] of [
  [process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(lookup).get();
  db.close();
  const base="http://127.0.0.1:"+port;
  const path="/tmp/preview-"+port;
  mkdirSync(path+"/designs/sample",{recursive:true});
  writeFileSync(path+"/designs/sample/index.html","<!doctype html><title>Sample</title>");
  writeFileSync(path+"/designs/sample/page.css","body { color: blue }");
  mkdirSync(path+"/designs/kit",{recursive:true});
  mkdirSync(path+"/designs/systems/site/kit",{recursive:true});
  writeFileSync(path+"/designs/tokens.css",":root { --text: navy }");
  writeFileSync(path+"/designs/kit/app.css","body { color: navy }");
  writeFileSync(path+"/designs/systems/site/kit/site.css","p { margin: 0 }");
  writeFileSync(path+"/designs/owner.css","p { color: navy }");
  const post=(url,body)=>fetch(base+url,{method:"POST",headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},body:JSON.stringify(body)});
  assert((await post("/api/projects",{name:"studio",path})).ok);
  const mint=await post("/api/design-preview",{projectName:"studio",slug:"sample",purpose:"standalone"});
  const data=(await mint.json()).data;
  assert.equal(mint.status,200);
  assert.match(data.token,/^[a-f0-9-]{36}$/);
  assert.equal(data.rotated,false);
  assert.equal(data.url,"/api/design-preview/content/"+data.token+"/sample/index.html");
  const version="20261201-080000-abcd";
  const history=path+"/designs/sample/.design/history/"+version;
  mkdirSync(history+"/files",{recursive:true});
  writeFileSync(history+"/meta.json",JSON.stringify({id:version,createdAt:"2026-12-01T00:00:00.000Z",reason:"manual",fileCount:1,bytes:2,treeHash:"a".repeat(64)}));
  writeFileSync(history+"/files/design.json",JSON.stringify({title:"Pinned Deck",kind:"slides",variants:[{file:"second.html",label:" Deck  two "},{file:"missing.html"},{file:"index.html",label:"Intro"}]}));
  writeFileSync(history+"/files/second.html","<p>Second</p>");
  const share=await post("/api/project/studio/designs/sample/shares",{version,expiresAt:null});
  const shareBody=await share.json();
  assert.equal(share.status,201,JSON.stringify(shareBody));
  const link=shareBody.data.link.path;
  shells.push(async () => {
    const frame=await fetch(base+link+"/f/sample/second.html?n=abcdefghijklmnop");
    assert.equal(frame.status,200);
    const guestHtml=await frame.text();
    assert.match(guestHtml,/data-instrumented="1"/);
    assert.match(guestHtml,/data-css-gens="\{\}"/);
    const info=await fetch(base+link+"/info");
    assert.equal(info.status,200);
    const details=(await info.json()).data;
    assert.deepEqual(details,{linkId:shareBody.data.link.id,versionId:version,versionCreatedAt:"2026-12-01T00:00:00.000Z",expiresAt:null,slug:"sample",title:"Pinned Deck",kind:"slides",entry:"index.html",variants:[{file:"index.html",label:"Intro"},{file:"second.html",label:"Deck two"}]});
    const r=await fetch(base+link);
    assert.equal(r.status,200);
    const html=await r.text();
    assert.match(html,/<html/i);
    const direct=await fetch(base+"/design-share-page/index.html");
    assert.equal(direct.status,404);
    const head=await fetch(base+link,{method:"HEAD"});
    assert.equal(head.status,200);
    assert.equal(await head.text(),"");
    return [guestHtml,html,...["content-security-policy","cache-control","x-robots-tag","referrer-policy","x-content-type-options"].map(k=>r.headers.get(k))];
  });
  snapshotChecks.push(async () => {
    const url="/api/project/studio/designs/sample/shares";
    const current=async()=>{
      const r=await post(url,{version:"current",expiresAt:null});
      assert.equal(r.status,201);
      return (await r.json()).data.link;
    };
    const first=await current();
    const same=await current();
    assert.equal(first.snapshotId,same.snapshotId);
    const css=p=>fetch(base+p+"/f/sample/page.css").then(r=>r.text());
    const before=await css(first.path);
    writeFileSync(path+"/designs/sample/page.css","h1{color:green}");
    writeFileSync(path+"/designs/sample/banner.css","body{margin:0}");
    assert.equal(await css(first.path),before);
    const headers={Authorization:"Bearer "+token,"Content-Type":"application/json"};
    const preview=await fetch(base+url+"/"+first.id+"/changes",{headers});
    assert.equal(preview.status,200);
    const predicted=(await preview.json()).data.changedFiles;
    const r=await fetch(base+url+"/"+first.id,{method:"PATCH",headers,body:JSON.stringify({repin:true})});
    assert.equal(r.status,200);
    const result=(await r.json()).data;
    assert.deepEqual(result.changedFiles,predicted);
    assert.notEqual(result.link.snapshotId,first.snapshotId);
    assert.equal(result.link.path,first.path);
    assert.equal(await css(first.path),"h1{color:green}");
    assert.equal(await css(same.path),before);
    const meta=JSON.parse(await Bun.file(path+"/designs/sample/.design/history/"+result.link.snapshotId+"/meta.json").text());
    const history=base+"/api/project/studio/designs/sample/history";
    const list=async()=>{const r=await fetch(history,{headers});assert.equal(r.status,200);return (await r.json()).data};
    const rows=await list();
    assert(rows.some(v=>v.id===first.snapshotId));
    const restore=async id=>{
      const r=await fetch(history+"/"+id+"/restore",{method:"POST",headers});
      const body=await r.json();assert.equal(r.status,200,JSON.stringify(body));
      assert.equal(body.data.restored,id);
      return body.data.previousStateId;
    };
    writeFileSync(path+"/designs/sample/local.txt","recover me");
    const previous=await restore(first.snapshotId);
    assert.equal(await Bun.file(path+"/designs/sample/page.css").text(),before);
    assert.equal(await Bun.file(path+"/designs/sample/banner.css").exists(),false);
    assert.equal(await Bun.file(path+"/designs/sample/local.txt").exists(),false);
    assert((await list()).some(v=>v.id===previous&&v.reason==="pre-restore"&&v.restoreOf===first.snapshotId));
    await restore(previous);
    assert.equal(await Bun.file(path+"/designs/sample/local.txt").text(),"recover me");
    assert.equal(await Bun.file(path+"/designs/sample/page.css").text(),"h1{color:green}");
    const dot=path+"/designs/sample/.design";
    const staged="tmp-"+previous;
    mkdirSync(dot+"/"+staged);
    writeFileSync(dot+"/"+staged+"/local.txt","interrupted restore");
    writeFileSync(dot+"/restore-journal.json",JSON.stringify({id:previous,tmp:staged,phase:"swapping",names:["local.txt"]}));
    await current();
    assert.equal(await Bun.file(path+"/designs/sample/local.txt").text(),"interrupted restore");
    assert.equal(await Bun.file(dot+"/restore-journal.json").exists(),false);
    assert.equal(await Bun.file(path+"/designs/sample/page.css").exists(),false);
    return [result.changedFiles,meta.treeHash,meta.bytes,meta.fileCount];
  });
  owners.push(async () => {
    const headers={Authorization:"Bearer "+token};
    const url=base+"/api/project/studio/designs/sample/shares";
    const list=await fetch(url,{headers});
    assert.deepEqual((await list.json()).data.links,[shareBody.data.link]);
    const id=shareBody.data.link.id;
    const remove=u=>fetch(u,{method:"DELETE",headers});
    const foreign=await remove(url.replace("/sample/","/different/")+"/"+id);
    assert.equal(foreign.status,404);
    const patch=async body=>{
      const r=await fetch(url+"/"+id,{method:"PATCH",headers:{...headers,"Content-Type":"application/json"},body:JSON.stringify(body)});
      return [r.status,await r.json()];
    };
    const [changed,updated]=await patch({label:"  review  ",expiresAt:null,newCode:true});
    assert.equal(changed,200);
    const fresh=updated.data.link;
    assert.equal(fresh.label,"review");
    assert.equal(fresh.status,"active");
    assert.notEqual(link,fresh.path);
    assert.equal((await fetch(base+link)).status,404);
    assert.equal((await fetch(base+fresh.path)).status,200);
    const [status,revoked]=await patch({revoke:true});
    assert.equal(status,200);
    assert.equal(revoked.data.link.status,"revoked");
    assert.equal(revoked.data.link.path,null);
    assert.equal((await fetch(base+fresh.path)).status,404);
    const closed=await fetch(base+fresh.path+"/info");
    assert.equal(closed.status,404);
    assert.deepEqual(await closed.json(),{ok:false,error:"This link is no longer valid"});
    const refusals=[];
    for(const [body,expected] of [[{newCode:true},409],[{revoke:false},400],[{},400]]) {
      const [status,data]=await patch(body);
      assert.equal(status,expected);
      refusals.push(data);
    }
    const deleted=await remove(url+"/"+id);
    assert.equal(deleted.status,200);
    assert.deepEqual((await deleted.json()).data,{deleted:id});
    assert.equal((await fetch(base+link+"/f/systems/default/tokens.css")).status,404);
    const empty=await fetch(url,{headers});
    assert.deepEqual((await empty.json()).data.links,[]);
    return [await foreign.json(),refusals];
  });
  guests.push(async(tail,kitIsDesign=false)=>{
    if(kitIsDesign)writeFileSync(path+"/designs/kit/design.json","{}");
    const r=await fetch(base+link+"/f/"+tail);
    return [r.status,r.headers.get("content-type")==="application/json"?await r.json():await r.text()];
  });
  canvases.push(async()=>{
    writeFileSync(path+"/designs/sample/index.html",'<html><head><link rel="stylesheet" href="page.css"></head><body>🎨<p>Hi</p></body></html>');
    const body={projectName:"studio",slug:"sample",purpose:"canvas"};
    const response=await post("/api/design-preview",body);
    assert.equal(response.status,200);
    const cap=(await response.json()).data;
    const r=await fetch(base+cap.url+"?n=abcdefghijklmnop");
    const html=await r.text();
    const refreshed=await post("/api/design-preview",{...body,token:cap.token});
    const updated=(await refreshed.json()).data;
    assert.equal(updated.token,cap.token);
    assert.equal(updated.rotated,false);
    assert(updated.expiresAt>=cap.expiresAt);
    return [r.status,r.headers.get("x-ppm-instrumented"),r.headers.get("x-ppm-gen"),new Bun.CryptoHasher("sha256").update(html).digest("hex")];
  });
  printers.push(async(kind)=>{
    writeFileSync(path+"/designs/sample/design.json",JSON.stringify({kind,title:"Sample",entry:"index.html"}));
    const mint=await post("/api/design-preview",{projectName:"studio",slug:"sample",purpose:"print"});
    assert.equal(mint.status,200);
    const cap=(await mint.json()).data;
    const res=await fetch(base+cap.url);
    const html=await res.text();
    const csp=res.headers.get("content-security-policy");
    assert(csp.startsWith("sandbox allow-scripts allow-modals;"));
    assert(html.includes('data-ppm-print="1"'));
    const refresh=await post("/api/design-preview",{projectName:"studio",slug:"sample",purpose:"print",token:cap.token});
    return [res.status,html,csp.replaceAll(cap.token,"TOKEN").replaceAll(":"+port,"PORT"),refresh.status,await refresh.json()];
  });
  clients.push(async tail=>{
    const route=tail.replace("TOKEN",data.token);
    const res=await fetch(base+"/api/design-preview/content/"+route);
    const headers=["content-type","content-security-policy","x-ppm-gen","x-ppm-instrumented","access-control-allow-origin","referrer-policy","cache-control","x-content-type-options"]
      .map(k=>res.headers.get(k)?.replaceAll(data.token,"TOKEN").replaceAll(":"+port,"PORT"));
    return [res.status,headers,headers[0]==="application/json"?await res.json():await res.text()];
  });
}
for(const [tail,status] of [["TOKEN/sample/index.html",200],["TOKEN/sample/page.css",200],["TOKEN/tokens.css",200],["TOKEN/systems/default/tokens.css",200],["TOKEN/systems/default/owner.css",200],["TOKEN/systems/default/kit/app.css",200],["TOKEN/systems/site/kit/site.css",200],["TOKEN/other/index.html",403],["expired/sample/index.html?n=abcdefghijklmnop",404],["expired/sample/page.css",404]]){
  const [ts,rs]=await Promise.all(clients.map(run=>run(tail)));
  assert.equal(ts[0],status);
  assert.deepEqual(rs,ts,tail);
  console.log("PASS",tail);
}

for(const kind of ["page","slides"]){
  const [ts,rs]=await Promise.all(printers.map(run=>run(kind)));
  assert.deepEqual(rs,ts,kind);
  console.log("PASS print",kind);
}

for(const [asset,status,kitIsDesign] of [
  ["systems/default/owner.css",403,false],
  ["systems/default/kit/app.css",200,false],
  ["systems/site/kit/site.css",403,false],
  ["systems/default/kit/app.css",403,true],
]){
  const [ts,rs]=await Promise.all(guests.map(run=>run(asset,kitIsDesign)));
  assert.equal(ts[0],status);
  assert.deepEqual(rs,ts);
  console.log("PASS guest",asset,status);
}

const [canvasTs,canvasRs]=await Promise.all(canvases.map(run=>run()));
assert.equal(canvasTs[1],"1");
assert.deepEqual(canvasRs,canvasTs);
console.log("PASS instrumented canvas bytes, CSS generations and refresh");

const [shellTs,shellRs]=await Promise.all(shells.map(run=>run()));
assert.deepEqual(shellRs,shellTs);
console.log("PASS scoped guest shell bytes and policy");
const [ownerTs,ownerRs]=await Promise.all(owners.map(run=>run()));
assert.deepEqual(ownerRs,ownerTs);
console.log("PASS share listing, scoped deletion and guest invalidation");

const [snapTs,snapRs]=await Promise.all(snapshotChecks.map(run=>run()));
assert.deepEqual(snapRs,snapTs);
assert.deepEqual(snapTs[0],{added:["banner.css"],changed:["page.css"],removed:[],truncated:false});
console.log("PASS current snapshot, re-pin, restore, undo and interrupted swap recovery");
