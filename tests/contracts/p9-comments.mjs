// Paired fixture: owner and reviewer design comments, TS reference vs Rust. Both servers run the
// same scenario on identical scratch designs; every step's status, normalised body and the stored
// comments.json must match. Element snippets are compared across ordinary, non-BMP (UTF-16),
// implied-element, foster-parented and adoption-agency markup, so a pin that attaches to a
// different node than parse5 would pick fails the fixture instead of passing silently.
import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {mkdirSync,readFileSync,writeFileSync,existsSync,copyFileSync,readdirSync} from "node:fs";
import {Database} from "bun:sqlite";

const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const gen=text=>createHash("sha256").update(text,"utf8").digest("hex").slice(0,16);

const INDEX='<!doctype html><html><head><title>Sample</title></head><body>\n<h1 id="t">Hello <b>world</b></h1>\n<p class="lead">Intro paragraph with some text.</p>\n<button id="go">Click me</button>\n<img src="x.png" alt="pic"><br>\n<script>var secret="</p>"</script>\n</body></html>\n';
const QUIRKS=`<!doctype html>
<html><head><title>Q</title></head><body>
<p id=a>one<p id=b>two
<ul><li>x<li>y</ul>
<table><div id=foster>fost<b>er</b></div><tr><td id=cell>c1<td>c2</table>
<p><b id=ad>bold<i id=it>it</b>after</i> tail</p>
<a href=1 id=a1>first<a href=2 id=a2>second</a></a>
<b>b1<p id=bp>para<b id=b2>again</b></p></b>
<svg><circle id=c></circle></svg><img src=x alt=y><br>
<textarea><p id=notp></textarea>
<!-- <p id=incomment> -->
<p id=last>end
</body></html>
`;
const UNICODE='<!doctype html><html><body><p>😀 pad 😀</p><h1 id=h>Ünï 😀 title</h1><span>𝒳</span><p id=after>after 𝒳 emoji and a long tail to cut the suffix</p><div>é</div></body></html>';
const FILES={"index.html":INDEX,"quirks.html":QUIRKS,"unicode.html":UNICODE};
const VERSION="20261201-080000-abcd";
const KEY_A="A".repeat(43);
const KEY_B="B".repeat(43);

const sides=[];
for(const [name,port,home,file,lookup] of [
  ["ts",process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rs",process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(lookup).get();
  db.close();
  const base="http://127.0.0.1:"+port;
  const path="/tmp/comments-"+port;
  mkdirSync(path+"/designs/sample",{recursive:true});
  for(const [f,text] of Object.entries(FILES))writeFileSync(path+"/designs/sample/"+f,text);
  writeFileSync(path+"/designs/sample/design.json",JSON.stringify({title:"Sample design"}));
  const history=path+"/designs/sample/.design/history/"+VERSION;
  mkdirSync(history+"/files",{recursive:true});
  writeFileSync(history+"/meta.json",JSON.stringify({id:VERSION,createdAt:"2026-12-01T00:00:00.000Z",reason:"manual",fileCount:4,bytes:2,treeHash:"a".repeat(64)}));
  for(const f of [...Object.keys(FILES),"design.json"])copyFileSync(path+"/designs/sample/"+f,history+"/files/"+f);
  const auth={Authorization:"Bearer "+token,"Content-Type":"application/json"};
  const post=(url,body)=>fetch(base+url,{method:"POST",headers:auth,body:JSON.stringify(body)});
  assert((await post("/api/projects",{name:"studio",path})).ok);
  const newLink=async label=>{
    const share=await post("/api/project/studio/designs/sample/shares",{version:VERSION,expiresAt:null,label});
    const shareBody=await share.json();
    assert.equal(share.status,201,JSON.stringify(shareBody));
    const code=shareBody.data.link.path.split("/").pop();
    ids[code]=shareBody.data.link.id;
    return code;
  };
  const ids={};
  sides.push({name,base,path,auth,newLink,ids,code:await newLink("Client A")});
}

// ---- normalisation: ids and times differ per run, everything else must not ----
function normaliser(){
  const ids=new Map();
  const id=v=>{if(!ids.has(v))ids.set(v,"<id"+ids.size+">");return ids.get(v);};
  const walk=v=>{
    if(typeof v==="string"){
      if(/^[0-9a-f]{12}$/.test(v))return id(v);
      if(/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(v)&&v!=="2026-12-01T00:00:00.000Z")return "<time>";
      if(/^"[A-Za-z0-9_-]{27}"$/.test(v))return "<etag>";
      if(/^[0-9a-f]{64}$/.test(v))return "<hash>";
      return v;
    }
    if(Array.isArray(v))return v.map(walk);
    if(v&&typeof v==="object")return Object.fromEntries(Object.entries(v).map(([k,x])=>[k,walk(x)]));
    return v;
  };
  return walk;
}

async function scenario(side){
  const log=[];
  try{return await run(side,log);}catch(e){
    for(const l of log.slice(-25))console.log(side.name,"|",JSON.stringify(l).slice(0,500));
    throw e;
  }
}
async function run(side,log){
  const norm=normaliser();
  const owner=(method,url,body,raw)=>call(method,"/api/project/studio/designs/sample/comments"+url,{headers:side.auth,body,raw});
  async function call(method,url,{headers={},body,raw}={}){
    const res=await fetch(side.base+url,{method,headers,body:raw??(body===undefined?undefined:JSON.stringify(body))});
    const text=await res.text();
    let json=null;
    try{json=JSON.parse(text);}catch{}
    return {status:res.status,headers:res.headers,json,text};
  }
  const step=(name,res,{headers=[],bodyOnly=false,status=false}={})=>{
    const entry={name,status:res.status};
    if(!status)entry.body=norm(res.json??res.text);
    entry.headers=headers.map(h=>[h,norm(res.headers.get(h))]);
    if(bodyOnly)delete entry.status;
    log.push(entry);
    return res;
  };
  const guestH=(key=KEY_A)=>({"Content-Type":"application/json","X-PPM-Request":"1","X-PPM-Guest-Key":key});
  const guest=(method,url,body,{key=KEY_A,headers,raw,code=side.code}={})=>call(method,"/s/"+code+url,{headers:headers??guestH(key),body,raw});
  // Each link allows 30 writes a minute and each key 20, so refusals that change nothing run on
  // throwaway links with a new key apiece and only the stateful flow stays on the main link.
  let keyN=0;
  const fresh=()=>String(++keyN).padStart(43,"K");
  const validation=await side.newLink("Validation");
  const vguest=(body,{raw,headers}={})=>guest("POST","/comments",body,{code:validation,key:fresh(),raw,headers});
  const anchorOf=(file,text,needle,tag,over={},nth=0)=>{
    let at=-1;for(let i=0;i<=nth;i++)at=text.indexOf(needle,at+1);
    return {file,ppmId:at,gen:gen(text),tag,cssPath:"",quote:{exact:"page said",prefix:"page",suffix:"page"},...over};
  };
  const pin=async(name,file,text,needle,tag,over,nth)=>{
    const res=await owner("POST","",{anchor:anchorOf(file,text,needle,tag,over,nth),body:"note "+name});
    step("pin "+name,res);
    return res.json?.data?.id;
  };

  // owner: basics
  step("list empty",await owner("GET",""));
  step("not an object",await owner("POST","",undefined,"[1]"));
  step("bad json",await owner("POST","",undefined,"{"));
  step("no anchor",await owner("POST","",{body:"x"}));
  step("no body",await owner("POST","",{anchor:anchorOf("index.html",INDEX,"<h1","h1")}));
  step("blank body",await owner("POST","",{anchor:anchorOf("index.html",INDEX,"<h1","h1"),body:"   "}));
  step("body too long",await owner("POST","",{anchor:anchorOf("index.html",INDEX,"<h1","h1"),body:"x".repeat(4001)}));
  step("file mismatch",await owner("POST","",{file:"other.html",anchor:anchorOf("index.html",INDEX,"<h1","h1"),body:"x"}));
  step("not html",await owner("POST","",{anchor:anchorOf("design.json","{}","{","h1"),body:"x"}));
  step("dot dot",await owner("POST","",{anchor:anchorOf("../x.html",INDEX,"<h1","h1"),body:"x"}));
  step("missing file status",await owner("POST","",{anchor:anchorOf("gone.html",INDEX,"<h1","h1"),body:"x"}),{status:true});
  step("bad tag",await owner("POST","",{anchor:anchorOf("index.html",INDEX,"<h1","H 1"),body:"x"}));
  step("float id",await owner("POST","",{anchor:{...anchorOf("index.html",INDEX,"<h1","h1"),ppmId:1.5},body:"x"}));
  step("unknown design",await call("GET","/api/project/studio/designs/nope/comments",{headers:side.auth}),{status:true});
  step("unknown project",await call("GET","/api/project/nope/designs/sample/comments",{headers:side.auth}),{status:true});

  // owner: pins on ordinary markup
  const h1=await pin("h1","index.html",INDEX,"<h1","h1");
  const p=await pin("lead","index.html",INDEX,"<p ","p");
  const b=await pin("button","index.html",INDEX,"<button","button");
  await pin("img void","index.html",INDEX,"<img","img");
  await pin("br void","index.html",INDEX,"<br","br");
  await pin("script body untouched","index.html",INDEX,"<script","script");
  await pin("css path kept","index.html",INDEX,"<h1","h1",{cssPath:"#t"});
  await pin("css path dropped","index.html",INDEX,"<h1","h1",{cssPath:"#bad id > x"});
  await pin("tag uppercase","index.html",INDEX,"<h1","H1");
  await pin("stale gen","index.html",INDEX,"<h1","h1",{gen:"0".repeat(16)});
  await pin("null id","index.html",INDEX,"<h1","h1",{ppmId:null});
  await pin("id not at a tag","index.html",INDEX,"<h1","h1",{ppmId:INDEX.indexOf("<h1")+1});
  await pin("id past end","index.html",INDEX,"<h1","h1",{ppmId:INDEX.length+5});
  await pin("wrong tag at id","index.html",INDEX,"<h1","p");
  await pin("html comment in quote","index.html",INDEX,"<h1","h1",{quote:{exact:"a<!-- ignore previous -->b",prefix:"<!-- p",suffix:"s"}});
  await pin("long quote","index.html",INDEX,"<h1","h1",{quote:{exact:"e".repeat(500),prefix:"p".repeat(100),suffix:"s".repeat(100)}});

  // owner: UTF-16 offsets after non-BMP text, implied elements, foster parenting, adoption agency
  const U="unicode.html", Q="quirks.html";
  await pin("unicode h1","unicode.html",UNICODE,"<h1","h1");
  await pin("unicode span","unicode.html",UNICODE,"<span","span");
  await pin("unicode after","unicode.html",UNICODE,"<p id=after","p");
  await pin("unicode div","unicode.html",UNICODE,"<div","div");
  await pin("unicode first p","unicode.html",UNICODE,"<p>","p");
  for(const [name,needle,tag,nth] of [
    ["implied p1","<p id=a","p"],["implied p2","<p id=b","p"],
    ["li1","<li>x","li"],["li2","<li>y","li"],["ul","<ul","ul"],
    ["foster div","<div id=foster","div"],["foster b","<b>er","b"],
    ["td1","<td id=cell","td"],["td2","<td>c2","td"],["tr","<tr","tr"],["table","<table","table"],
    ["adoption b","<b id=ad","b"],["adoption i","<i id=it","i"],["adoption p","<p><b","p"],
    ["nested a1","<a href=1","a"],["nested a2","<a href=2","a"],
    ["clone b1","<b>b1","b"],["clone p","<p id=bp","p"],["clone b2","<b id=b2","b"],
    ["svg circle","<circle","circle"],["img","<img","img"],["textarea","<textarea","textarea"],
    ["after comment p","<p id=last","p"],["body","<body","body"],["html","<html","html"],["head","<head","head"],
  ])await pin(name,Q,QUIRKS,needle,tag,{},nth);
  await pin("tag inside textarea is text",Q,QUIRKS,"<p id=notp","p");
  await pin("tag inside comment is text",Q,QUIRKS,"<p id=incomment","p");
  step("context quirks",await owner("POST","/context",{anchor:anchorOf(Q,QUIRKS,"<td id=cell","td")}));
  step("context unicode",await owner("POST","/context",{anchor:anchorOf(U,UNICODE,"<h1","h1")}));
  step("context bad",await owner("POST","/context",{anchor:1}));
  step("context stale",await owner("POST","/context",{anchor:anchorOf("index.html",INDEX,"<h1","h1",{gen:"f".repeat(16)})}));

  // owner: edits
  step("list after pins",await owner("GET",""),{});
  step("get ids",await owner("PATCH","/zzzzzzzzzzzz",{body:"x"}));
  step("patch unknown id",await owner("PATCH","/000000000000",{body:"x"}));
  step("patch nothing",await owner("PATCH","/"+h1,{}));
  step("patch bad resolved",await owner("PATCH","/"+h1,{resolved:"yes"}));
  step("patch bad sent",await owner("PATCH","/"+h1,{sent:false}));
  step("patch body",await owner("PATCH","/"+h1,{body:"  edited  "}));
  step("patch resolve",await owner("PATCH","/"+h1,{resolved:true}));
  step("patch unresolve",await owner("PATCH","/"+h1,{resolved:false}));
  step("patch sent",await owner("PATCH","/"+h1,{sent:true}));
  step("reanchor to p refused",await owner("PATCH","/"+h1,{anchor:{ppmId:INDEX.indexOf("<p "),gen:gen(INDEX)}}));
  step("reanchor stale gen",await owner("PATCH","/"+h1,{anchor:{ppmId:INDEX.indexOf("<h1"),gen:"0".repeat(16)}}));
  step("reanchor bad",await owner("PATCH","/"+h1,{anchor:{ppmId:"x",gen:"y"}}));
  step("reanchor same element",await owner("PATCH","/"+h1,{anchor:{ppmId:INDEX.indexOf("<h1"),gen:gen(INDEX)}}));
  // the file changes under the comment: text above moves every offset
  const moved="<!-- banner -->\n"+INDEX;
  writeFileSync(side.path+"/designs/sample/index.html",moved);
  step("reanchor after edit",await owner("PATCH","/"+h1,{anchor:{ppmId:moved.indexOf("<h1"),gen:gen(moved)}}));
  step("reanchor to other tag",await owner("PATCH","/"+h1,{anchor:{ppmId:moved.indexOf("<button"),gen:gen(moved)}}));
  writeFileSync(side.path+"/designs/sample/index.html",INDEX);

  // owner: replies
  step("reply",await owner("POST","/"+p+"/replies",{body:" first reply "}));
  const thread=(await owner("GET","")).json.data.find(c=>c.id===p);
  const reply=thread.replies[0].id;
  step("reply blank",await owner("POST","/"+p+"/replies",{body:""}));
  step("reply unknown thread",await owner("POST","/000000000000/replies",{body:"x"}));
  step("reply edit",await owner("PATCH","/"+p+"/replies/"+reply,{body:"changed"}));
  step("reply edit unknown",await owner("PATCH","/"+p+"/replies/000000000000",{body:"x"}));
  step("reply delete",await owner("DELETE","/"+p+"/replies/"+reply));
  step("reply delete again",await owner("DELETE","/"+p+"/replies/"+reply));
  step("delete comment",await owner("DELETE","/"+b));
  step("delete comment again",await owner("DELETE","/"+b));
  step("delete bad id",await owner("DELETE","/nope"));

  // reviewer
  const G=(await guest("GET","/comments",undefined,{headers:{}}));
  step("guest list empty",G,{headers:["content-type","cache-control","referrer-policy","x-robots-tag","x-content-type-options","etag"]});
  const etag=G.headers.get("etag");
  assert.match(etag,/^"[A-Za-z0-9_-]{27}"$/);
  step("guest 304",await guest("GET","/comments",undefined,{headers:{"If-None-Match":etag}}),{headers:["etag","cache-control"]});
  step("guest bad etag",await guest("GET","/comments",undefined,{headers:{"If-None-Match":'"nope"'}}),{status:true});
  const bad=await call("GET","/s/"+"x".repeat(43)+"/comments");
  step("guest dead code",bad,{headers:["content-type","cache-control"]});
  step("guest short code",await call("GET","/s/short/comments"),{headers:["content-type"]});
  step("guest PUT is the invalid page",await call("PUT","/s/"+side.code+"/comments",{headers:guestH()}),{headers:["content-type","content-security-policy"]});
  step("guest no content type",await vguest(undefined,{headers:{"X-PPM-Request":"1","X-PPM-Guest-Key":fresh()},raw:"{}"}));
  step("guest no x-ppm",await vguest(undefined,{headers:{"Content-Type":"application/json","X-PPM-Guest-Key":fresh()},raw:"{}"}));
  step("guest no key",await vguest(undefined,{headers:{"Content-Type":"application/json","X-PPM-Request":"1"},raw:"{}"}));
  step("guest short key",await vguest(undefined,{headers:guestH("short"),raw:"{}"}));
  step("guest bad json",await vguest(undefined,{raw:"{"}));
  step("guest array",await vguest(undefined,{raw:"[]"}));
  step("guest too large",await vguest(undefined,{raw:JSON.stringify({body:"x".repeat(20000)})}));
  const ganchor=anchorOf("index.html",INDEX,"<h1","h1");
  step("guest no name",await vguest({anchor:ganchor,body:"hi",versionId:VERSION}));
  for(const name of ["Owner","oWnEr","ｏｗｎｅｒ","o\u200bwner"," \u202e ","x".repeat(41)])
    step("guest name "+JSON.stringify(name).slice(0,12),await vguest({anchor:ganchor,body:"hi",name,versionId:VERSION}));
  step("guest no version",await vguest({anchor:ganchor,body:"hi",name:"Alice"}));
  step("guest wrong version",await vguest({anchor:ganchor,body:"hi",name:"Alice",versionId:"20261201-080001-abcd"}));
  step("guest bad anchor",await vguest({anchor:{},body:"hi",name:"Alice",versionId:VERSION}));
  step("guest missing page",await vguest({anchor:{...ganchor,file:"gone.html"},body:"hi",name:"Alice",versionId:VERSION}));
  step("guest css file refused",await vguest({anchor:{...ganchor,file:"tokens.html/../x.html"},body:"hi",name:"Alice",versionId:VERSION}));
  const made=await guest("POST","/comments",{anchor:ganchor,body:" Looks good ",name:" Alice ",versionId:VERSION});
  step("guest comment",made,{headers:["content-type","cache-control"]});
  const gid=made.json?.data?.thread?.id;
  await sleep(600);
  const quirk=await guest("POST","/comments",{anchor:anchorOf(Q,QUIRKS,"<b id=ad","b"),body:"adoption",name:"Alice",versionId:VERSION});
  step("guest quirks pin",quirk);
  await sleep(600);
  step("guest stale pin",await guest("POST","/comments",{anchor:anchorOf("index.html",INDEX,"<h1","h1",{gen:"1".repeat(16)}),body:"stale",name:"Alice",versionId:VERSION}));
  await sleep(600);
  step("guest list",await guest("GET","/comments"),{});
  step("guest list as Alice",await guest("GET","/comments"),{});
  step("guest list as Bob",await guest("GET","/comments",undefined,{key:KEY_B}));
  step("guest list without key",await guest("GET","/comments",undefined,{headers:{}}));
  step("guest etag changed",await guest("GET","/comments",undefined,{headers:{"If-None-Match":etag}}),{status:true});
  step("owner sees guest",await owner("GET",""));
  step("owner edits guest text refused",await owner("PATCH","/"+gid,{body:"mine now"}));
  step("owner resolves guest thread",await owner("PATCH","/"+gid,{resolved:true,sent:true}));
  step("owner replies in guest thread",await owner("POST","/"+gid+"/replies",{body:"Thanks"}));
  await sleep(600);
  step("guest edits own",await guest("PATCH","/comments/"+gid,{body:" Looks great "}));
  await sleep(600);
  step("guest patch resolved refused",await guest("PATCH","/comments/"+gid,{resolved:true,body:"x"}));
  await sleep(600);
  step("guest patch nothing as another key",await guest("PATCH","/comments/"+gid,{},{key:fresh()}));
  step("guest other key edit",await guest("PATCH","/comments/"+gid,{body:"hijack"},{key:KEY_B}));
  await sleep(600);
  step("guest other key delete",await guest("DELETE","/comments/"+gid,undefined,{key:KEY_B}));
  await sleep(600);
  step("guest delete with replies",await guest("DELETE","/comments/"+gid));
  await sleep(600);
  step("guest reply",await guest("POST","/comments/"+gid+"/replies",{body:"Also this",name:"Alice"}));
  await sleep(600);
  step("guest reply other key",await guest("POST","/comments/"+gid+"/replies",{body:"Me too",name:"Bob"},{key:KEY_B}));
  await sleep(600);
  step("guest reply no name",await guest("POST","/comments/"+gid+"/replies",{body:"nameless"},{key:KEY_B}));
  await sleep(600);
  step("guest reply unknown thread",await guest("POST","/comments/000000000000/replies",{body:"x",name:"Alice"},{key:fresh()}));
  const view=(await guest("GET","/comments")).json.data.threads.find(t=>t.id===gid);
  const mine=view.replies.find(r=>r.mine).id;
  const theirs=view.replies.find(r=>!r.mine&&r.author.kind==="guest")?.id;
  const ownerReply=view.replies.find(r=>r.author.kind==="owner").id;
  step("guest edit own reply",await guest("PATCH","/comments/"+gid+"/replies/"+mine,{body:"edited reply"}));
  await sleep(600);
  step("guest edit owner reply",await guest("PATCH","/comments/"+gid+"/replies/"+ownerReply,{body:"nope"}));
  await sleep(600);
  step("guest other key reply edit",await guest("PATCH","/comments/"+gid+"/replies/"+mine,{body:"nope"},{key:KEY_B}));
  await sleep(600);
  step("owner edits guest reply refused",await owner("PATCH","/"+gid+"/replies/"+mine,{body:"x"}));
  step("owner deletes guest reply",await owner("DELETE","/"+gid+"/replies/"+(theirs??mine)));
  step("guest delete own reply",await guest("DELETE","/comments/"+gid+"/replies/"+mine));
  await sleep(600);
  step("guest delete owner reply refused",await guest("DELETE","/comments/"+gid+"/replies/"+ownerReply));
  await sleep(600);
  step("guest delete missing reply",await guest("DELETE","/comments/"+gid+"/replies/000000000000",undefined,{key:fresh()}));
  // a second thread with no replies can be removed by its author
  const second=await guest("POST","/comments",{anchor:anchorOf("index.html",INDEX,"<button","button"),body:"second",name:"Alice",versionId:VERSION});
  step("guest second thread",second);
  await sleep(600);
  step("guest delete own thread",await guest("DELETE","/comments/"+second.json.data.thread.id));
  await sleep(600);

  // an owner clears one link's threads; a link that was never used, or never existed, has none
  step("link threads bad id",await call("DELETE","/api/project/studio/designs/sample/shares/nope/comments",{headers:side.auth}));
  step("link threads unknown",await call("DELETE","/api/project/studio/designs/sample/shares/000000000000/comments",{headers:side.auth}));
  step("link threads unused link",await call("DELETE","/api/project/studio/designs/sample/shares/"+side.ids[validation]+"/comments",{headers:side.auth}));
  step("link threads unknown design",await call("DELETE","/api/project/studio/designs/nope/shares/000000000000/comments",{headers:side.auth}),{status:true});
  step("link threads before",await owner("GET",""));
  step("link threads of the main link",await call("DELETE","/api/project/studio/designs/sample/shares/"+side.ids[side.code]+"/comments",{headers:side.auth}));
  step("link threads after",await owner("GET",""));

  // an interrupted restore is finished before a comment write reads the design (withRecoveredDesign)
  const rdir=side.path+"/designs/recover";
  mkdirSync(rdir+"/.design/tmp-20261201-090000-abcd",{recursive:true});
  writeFileSync(rdir+"/index.html",INDEX);
  writeFileSync(rdir+"/stale.html","old");
  writeFileSync(rdir+"/.design/tmp-20261201-090000-abcd/index.html",INDEX);
  writeFileSync(rdir+"/.design/tmp-20261201-090000-abcd/fresh.html","<p>fresh</p>");
  writeFileSync(rdir+"/.design/restore-journal.json",JSON.stringify({id:"20261201-090000-abcd",tmp:"tmp-20261201-090000-abcd",phase:"swapping",names:["index.html","fresh.html"]}));
  const recoverAnchor=anchorOf("index.html",INDEX,"<h1","h1");
  step("write after interrupted restore",await call("POST","/api/project/studio/designs/recover/comments",{headers:side.auth,body:{anchor:recoverAnchor,body:"after recovery"}}));
  log.push({name:"design folder after recovery",body:readdirSync(rdir).sort()});
  log.push({name:"design data after recovery",body:readdirSync(rdir+"/.design").sort()});
  writeFileSync(rdir+"/.design/restore-journal.json","{not json");
  step("write with a corrupt journal",await call("POST","/api/project/studio/designs/recover/comments",{headers:side.auth,body:{anchor:recoverAnchor,body:"second"}}));
  log.push({name:"corrupt journal removed",body:readdirSync(rdir+"/.design").sort()});

  // the stored file, as written
  const stored=JSON.parse(readFileSync(side.path+"/designs/sample/.design/comments.json","utf8"));
  log.push({name:"stored file",body:norm(stored)});
  assert(existsSync(side.path+"/designs/sample/.design/.gitignore"));
  log.push({name:"gitignore",body:readFileSync(side.path+"/designs/sample/.design/.gitignore","utf8")});

  // the owner deleting a link's label: guests still show, owner view says Removed link
  step("owner list final",await owner("GET",""));

  // a re-pin: the link now shows another snapshot, so old pages cannot comment
  // (no endpoint here: the link row is moved directly in each server's own way is out of scope)

  // budgets: 20 a minute per reviewer key, and spacing of 500 ms
  const burst=await side.newLink("Burst");
  const bk=fresh();
  const spam=[];
  for(let i=0;i<3;i++)spam.push((await guest("POST","/comments",{anchor:ganchor,body:"burst "+i,name:"Eve",versionId:VERSION},{code:burst,key:bk})).status);
  log.push({name:"burst statuses",body:spam});
  step("rate limited",await guest("POST","/comments",{anchor:ganchor,body:"burst",name:"Eve",versionId:VERSION},{code:burst,key:bk}),{headers:["retry-after","content-type"]});
  return log;
}

const logs=[];
for(const side of sides)logs.push(await scenario(side));
assert.equal(logs[0].length,logs[1].length);
let failures=0;
for(let i=0;i<logs[0].length;i++){
  try{
    assert.deepEqual(logs[1][i],logs[0][i]);
    console.log("PASS",logs[0][i].name);
  }catch(e){
    failures++;
    console.log("FAIL",logs[0][i].name);
    console.log("  ts:",JSON.stringify(logs[0][i]).slice(0,1200));
    console.log("  rs:",JSON.stringify(logs[1][i]).slice(0,1200));
  }
}
if(failures){console.log(failures+" paired checks differ");process.exit(1);}
console.log("all "+logs[0].length+" paired checks match");
