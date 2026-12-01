// Paired fixture: the canvas's write routes (POST style, POST undo), TS reference vs Rust.
// Both servers run the same scenario on identical scratch projects; every step's status, normalised
// body and the files (and snapshots) left on disk must match.
import assert from "node:assert/strict";
import {mkdirSync,writeFileSync,readFileSync,readdirSync,existsSync,symlinkSync,rmSync,lstatSync} from "node:fs";
import {createHash} from "node:crypto";
import {Database} from "bun:sqlite";

const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const sides=[];
for(const [name,port,home,file,lookup] of [
  ["ts",process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rs",process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(lookup).get();
  db.close();
  sides.push({name,port,base:"http://127.0.0.1:"+port,token,path:"/tmp/edit-"+port,outside:"/tmp/edit-outside-"+port,auth:{Authorization:"Bearer "+token,"Content-Type":"application/json"}});
}
const gen=text=>createHash("sha256").update(text).digest("hex").slice(0,16);
const utf16=text=>text; // JS strings already count UTF-16 units
const byId=(text)=>{const m=/<div\b[^>]*\sid="one"/.exec(text);assert(m,"id one in "+JSON.stringify(text.slice(0,300)));return m.index;};
const idOf=(text,needle,nth=0)=>{let at=-1;for(let i=0;i<=nth;i++)at=text.indexOf(needle,at+1);assert(at>=0,needle+" in "+JSON.stringify(text.slice(0,400)));return at;};

const PAGE=`<!doctype html>
<html><head><title>Edit</title><style>.a{color:red}</style></head>
<body>
<div id="one">one</div>
<p style="color: red; margin:0">two</p>
<section style="width:10px !important;height : 5px;;">three</section>
<span STYLE='translate: 1px 1px'>four</span>
<img src="x.png" style="">
<h1>😀 emoji ✓ é</h1>
<div class="late">late</div>
<div style="WIDTH:1px;width:2px;translate:0 0">dup</div>
<p data-x='a>b' style="margin:1px">gt</p>
<button style = "color:blue">spaced</button>
</body></html>
`;
const normalise=(v,ids)=>{
  if(typeof v==="string")return v.replaceAll("/tmp/edit-"+sides[0].port,"<project>").replaceAll("/tmp/edit-"+sides[1].port,"<project>").replace(/\b\d{8}-\d{6}-[0-9a-f]{4}\b/g,"<version>");
  if(Array.isArray(v))return v.map(x=>normalise(x,ids));
  if(v&&typeof v==="object")return Object.fromEntries(Object.entries(v).map(([k,x])=>[k,k==="undoId"&&typeof x==="string"?"<undoId>":normalise(x,ids)]));
  return v;
};
function disk(dir){
  const out={};
  const walk=(d,rel)=>{
    for(const n of readdirSync(d).sort()){
      const p=d+"/"+n,st=lstatSync(p);
      if(st.isSymbolicLink())out[rel+n]="->";
      else if(st.isDirectory()){if(n==="history"||n===".design")continue;walk(p,rel+n+"/");}
      else if(/^design\.json$/.test(n)){const j=JSON.parse(readFileSync(p,"utf8"));delete j.updatedAt;out[rel+n]=j;}
      else out[rel+n]=readFileSync(p).toString("latin1");
    }
  };
  walk(dir,"");
  return out;
}
function history(dir){
  const h=dir+"/.design/history";
  if(!existsSync(h))return [];
  return readdirSync(h).map(id=>[id,JSON.parse(readFileSync(h+"/"+id+"/meta.json","utf8"))]).sort((a,b)=>a[1].createdAt<b[1].createdAt?-1:1).map(([id,m])=>{return {reason:m.reason,fileCount:m.fileCount,bytes:m.bytes,treeHash:m.treeHash,files:readdirSync(h+"/"+id+"/files").sort()};});
}

async function run(side){
  const log=[];
  const call=async(method,url,{body,raw}={})=>{
    const res=await fetch(side.base+url,{method,headers:side.auth,body:raw??(body===undefined?undefined:JSON.stringify(body))});
    const text=await res.text();
    let json=null;try{json=JSON.parse(text);}catch{}
    return {status:res.status,json,text};
  };
  const D="/api/project/studio/designs";
  const dir=side.path+"/designs/";
  const read=(slug,f="index.html")=>readFileSync(dir+slug+"/"+f);
  const step=(name,res,slug)=>{
    log.push({name,status:res.status,body:normalise(res.json??res.text),...(slug?{disk:disk(dir+slug),history:history(dir+slug)}:{})});
    return res;
  };
  const put=(slug,rel,data)=>{mkdirSync((dir+slug+"/"+rel).replace(/\/[^/]*$/,""),{recursive:true});writeFileSync(dir+slug+"/"+rel,data);};
  const manifest=slug=>put(slug,"design.json",JSON.stringify({title:slug,createdAt:"2026-01-01T00:00:00.000Z"}));
  const seed=(slug,text=PAGE)=>{put(slug,"index.html",text);manifest(slug);};

  rmSync(side.path,{recursive:true,force:true});rmSync(side.outside,{recursive:true,force:true});
  mkdirSync(side.path,{recursive:true});mkdirSync(side.outside,{recursive:true});
  {const pr=await call("POST","/api/projects",{body:{name:"studio",path:side.path}});assert(pr.status<300,side.name+" "+pr.status+" "+pr.text);}
  mkdirSync(dir,{recursive:true});

  // Posts one style write and records the answer with the design's files and snapshots.
  const edit=async(slug,name,body,{wait=true}={})=>{
    const res=await call("POST",D+"/"+slug+"/style",{body});
    step(name,res,slug);
    if(wait)await sleep(600);
    return res;
  };
  const target=(text,needle,nth=0)=>idOf(text,needle,nth);
  const ok=(slug,file="index.html")=>({file,gen:gen(read(slug,file).toString("utf8").replace(/^﻿/,"")),});

  // ---- refusals before any design exists ----
  for(const [name,raw] of [["array","[]"],["string",'"x"'],["null","null"],["bad json","{"],["empty",""]])
    step("style refused: body "+name,await call("POST",D+"/nope/style",{raw}));
  step("style: unknown project",await call("POST","/api/project/ghost/designs/x/style",{body:{}}));
  step("style: unknown design",await call("POST",D+"/nope/style",{body:{file:"index.html",gen:"0".repeat(16),ppmId:0,tag:"div",props:{width:"1px"}}}));
  step("undo: unknown project",await call("POST","/api/project/ghost/designs/x/undo",{body:{}}));
  step("undo: unknown design",await call("POST",D+"/nope/undo",{body:{undoId:"0".repeat(16)}}));
  step("style: GET is not a route",await call("GET",D+"/nope/style"));
  step("undo: GET is not a route",await call("GET",D+"/nope/undo"));
  step("style: PUT is not a route",await call("PUT",D+"/nope/style",{body:{}}));

  seed("page");
  const text=PAGE;
  const g=gen(text);
  const base={file:"index.html",gen:g,tag:"div",ppmId:byId(text),props:{width:"100px"}};
  // ---- validation (nothing is written) ----
  for(const [name,over] of [
    ["file missing",{file:undefined}],["file number",{file:5}],["file not html",{file:"style.css"}],["file traversal",{file:"../index.html"}],["file hidden",{file:".x.html"}],["file absolute",{file:"/etc/x.html"}],
    ["gen missing",{gen:undefined}],["gen uppercase",{gen:"ABCDEF0123456789"}],["gen short",{gen:"abc"}],["gen number",{gen:5}],
    ["ppmId missing",{ppmId:undefined}],["ppmId null",{ppmId:null}],["ppmId negative",{ppmId:-1}],["ppmId fraction",{ppmId:1.5}],["ppmId string",{ppmId:"5"}],["ppmId too big",{ppmId:2147483648}],
    ["tag missing",{tag:undefined}],["tag blank",{tag:""}],["tag invalid",{tag:"1div"}],["tag long",{tag:"a".repeat(33)}],["tag space",{tag:"d iv"}],["tag number",{tag:5}],
    ["props missing",{props:undefined}],["props empty",{props:{}}],["props array",{props:[]}],["props null",{props:null}],["props unknown key",{props:{color:"red"}}],["props four keys",{props:{width:"1px",height:"1px",translate:"1px 1px",x:"1"}}],
    ["width unit",{props:{width:"10em"}}],["width negative",{props:{width:"-1px"}}],["width number",{props:{width:10}}],["width decimals",{props:{width:"1.234px"}}],["width huge",{props:{width:"20001px"}}],
    ["translate one",{props:{translate:"1px"}}],["translate bad",{props:{translate:"1px,2px"}}],["translate huge",{props:{translate:"1px 30000px"}}],
  ])step("style refused: "+name,await call("POST",D+"/page/style",{body:{...base,...over}}),"page");
  await sleep(600);

  // ---- conflicts ----
  await edit("page","style: stale gen",{...base,gen:"1".repeat(16)});
  await edit("page","style: wrong tag",{...base,tag:"p"});
  await edit("page","style: no element at that id",{...base,ppmId:5});
  await edit("page","style: id past the end",{...base,ppmId:100000});
  await edit("page","style: id inside a tag",{...base,ppmId:base.ppmId+1});
  await edit("page","style: unknown file",{...base,file:"other.html"});
  put("page","sub/page.html",PAGE);
  await edit("page","style: file in a folder that is missing",{...base,file:"nosub/page.html"});
  await edit("page","style: folder component is a file",{...base,file:"index.html/x.html"});
  await edit("page","style: dot segments",{...base,file:"sub/../index.html",props:{width:"3px"}});
  await sleep(600);
  await edit("page","style: tag in upper case is lowered",{...base,tag:"DIV",props:{height:"7px"}});
  let cur=()=>({file:"index.html",gen:gen(read("page").toString("utf8"))});
  const html=()=>read("page").toString("utf8");
  const undoIds=[];
  const rec=res=>{undoIds.push(res.json?.data?.undoId??null);return res;};

  // ---- successful writes, one shape of element each ----
  let t=html();
  rec(await edit("page","style: element with no style attribute",{...cur(),tag:"div",ppmId:byId(t),props:{width:"100px",height:"50px"}}));
  t=html();
  rec(await edit("page","style: merge into existing style",{...cur(),tag:"p",ppmId:target(t,"<p style=\"color: red"),props:{translate:"10px -4px"}}));
  t=html();
  rec(await edit("page","style: replace an !important declaration",{...cur(),tag:"section",ppmId:target(t,"<section"),props:{width:"20px"}}));
  t=html();
  rec(await edit("page","style: upper-case STYLE attribute with quotes",{...cur(),tag:"span",ppmId:target(t,"<span"),props:{translate:"2px 3px",width:"9px"}}));
  t=html();
  rec(await edit("page","style: empty style attribute on a void element",{...cur(),tag:"img",ppmId:target(t,"<img"),props:{height:"12.5px"}}));
  t=html();
  rec(await edit("page","style: after a multi-byte heading (UTF-16 offsets)",{...cur(),tag:"div",ppmId:target(t,"<div class=\"late\">"),props:{translate:"1px 1px"}}));
  t=html();
  rec(await edit("page","style: duplicate declarations collapse",{...cur(),tag:"div",ppmId:target(t,"<div style=\"WIDTH"),props:{width:"5px"}}));
  t=html();
  rec(await edit("page","style: '>' inside an attribute value",{...cur(),tag:"p",ppmId:target(t,"<p data-x"),props:{height:"3px"}}));
  t=html();
  rec(await edit("page","style: spaces around the equals sign",{...cur(),tag:"button",ppmId:target(t,"<button"),props:{width:"4px",height:"4px",translate:"0px 0px"}}));
  rec(await edit("page","style: body is the target",{...cur(),tag:"body",ppmId:target(html(),"<body>"),props:{width:"800px"}}));
  rec(await edit("page","style: html element is the target",{...cur(),tag:"html",ppmId:target(html(),"<html>"),props:{width:"900px"}}));
  // The edits above are not rate limited as long as each waits 600 ms; now two in a row.
  t=html();
  const a=await edit("page","style: first of two quick writes",{...cur(),tag:"div",ppmId:byId(t),props:{width:"101px"}},{wait:false});rec(a);
  t=html();
  await edit("page","style: second write within 500 ms is limited",{...cur(),tag:"div",ppmId:byId(t),props:{width:"102px"}},{wait:false});
  await sleep(600);
  await edit("page","style: a limited write cost nothing",{...cur(),tag:"div",ppmId:byId(html()),props:{width:"103px"}});

  rec(await edit("page","style: width at the limit",{...cur(),tag:"div",ppmId:byId(html()),props:{width:"20000px"}}));
  rec(await edit("page","style: translate at the limit",{...cur(),tag:"div",ppmId:byId(html()),props:{translate:"-0.5px -20000px"}}));

  // ---- other file shapes ----
  seed("bom","﻿"+PAGE);
  await sleep(10);
  rec(await edit("bom","style: BOM file keeps its BOM",{file:"index.html",gen:gen(PAGE),tag:"div",ppmId:byId(PAGE),props:{width:"1px"}}));
  const crlf=PAGE.replaceAll("\n","\r\n");
  seed("crlf",crlf);
  rec(await edit("crlf","style: CRLF file",{file:"index.html",gen:gen(crlf),tag:"p",ppmId:target(crlf,"<p style=\"color: red"),props:{width:"6px"}}));
  const mixed="<!doctype html>\r\n<html>\r\n\r\n<body>\r<div id=\"a\">a</div>\r\n\r\n\n<p>b</p>\n\r\n<span>c</span>\r\r\n<i>d</i>\r</body></html>";
  seed("mixed",mixed);
  let mt=mixed;
  for(const tag of ["div","p","span","i"]){
    rec(await edit("mixed","style: mixed line endings, <"+tag+">",{file:"index.html",gen:gen(mt),tag,ppmId:mt.indexOf("<"+tag),props:{width:"5px"}}));
    mt=readFileSync(dir+"mixed/index.html","utf8");
  }
  const big="<!doctype html><html><body><div id=\"x\">x</div><!--"+"a".repeat(5*1024*1024)+"--></body></html>";
  seed("big",big);
  await edit("big","style: file above the instrument limit",{file:"index.html",gen:gen(big),tag:"div",ppmId:big.indexOf("<div"),props:{width:"1px"}});
  put("bad","index.html",Buffer.from([0x3c,0x64,0x69,0x76,0xff,0x3e]));manifest("bad");
  await edit("bad","style: file that is not UTF-8",{file:"index.html",gen:"0".repeat(16),tag:"div",ppmId:0,props:{width:"1px"}});
  seed("links");
  writeFileSync(side.outside+"/outside.html",PAGE);
  symlinkSync(side.outside+"/outside.html",dir+"links/linked.html");
  await edit("links","style: symlinked file is refused",{file:"linked.html",gen:gen(PAGE),tag:"div",ppmId:byId(PAGE),props:{width:"1px"}});
  put("links","sub/page.html",PAGE);
  rec(await edit("links","style: file in a sub folder",{file:"sub/page.html",gen:gen(PAGE),tag:"div",ppmId:byId(PAGE),props:{width:"2px"}}));
  mkdirSync(dir+"links/dir.html");
  await edit("links","style: a folder named .html",{file:"dir.html",gen:"0".repeat(16),tag:"div",ppmId:0,props:{width:"1px"}});

  // ---- undo ----
  seed("undo");
  const u0=readFileSync(dir+"undo/index.html","utf8");
  const U="/undo";
  const undo=async(slug,name,undoId,{wait=true}={})=>{
    const res=await call("POST",D+"/"+slug+U,{body:undoId===undefined?{}:{undoId}});
    step(name,res,slug);
    if(wait)await sleep(600);
    return res;
  };
  const w1=rec(await edit("undo","undo setup: first write",{file:"index.html",gen:gen(u0),tag:"div",ppmId:byId(u0),props:{width:"10px"}}));
  const id1=w1.json?.data?.undoId;
  const u1=readFileSync(dir+"undo/index.html","utf8");
  const w2=rec(await edit("undo","undo setup: second write",{file:"index.html",gen:gen(u1),tag:"p",ppmId:target(u1,"<p style=\"color: red"),props:{height:"9px"}}));
  const id2=w2.json?.data?.undoId;
  for(const [name,v] of [["missing",undefined],["null",null],["number",5],["short",""],["not hex","zzzzzzzzzzzzzzzz"],["upper","ABCDEF0123456789"],["too long","0".repeat(17)],["unknown","0123456789abcdef"],["array",[id1]]])
    await undo("undo","undo refused: undoId "+name,v,{wait:false});
  await undo("undo","undo: second write",id2);
  await undo("undo","undo: second write again",id2);
  await undo("undo","undo: first write",id1);
  // A newer edit in the same file, elsewhere, leaves an older edit undoable; one on the same spot does not.
  let ut=readFileSync(dir+"undo/index.html","utf8");
  const a1=rec(await edit("undo","undo setup: edit A",{file:"index.html",gen:gen(ut),tag:"div",ppmId:byId(ut),props:{width:"11px"}}));
  ut=readFileSync(dir+"undo/index.html","utf8");
  const b1=rec(await edit("undo","undo setup: edit B elsewhere",{file:"index.html",gen:gen(ut),tag:"section",ppmId:target(ut,"<section"),props:{width:"33px"}}));
  await undo("undo","undo: A after B (different spot)",a1.json?.data?.undoId);
  ut=readFileSync(dir+"undo/index.html","utf8");
  const c1=rec(await edit("undo","undo setup: edit C",{file:"index.html",gen:gen(ut),tag:"span",ppmId:target(ut,"<span"),props:{width:"44px"}}));
  ut=readFileSync(dir+"undo/index.html","utf8");
  rec(await edit("undo","undo setup: edit D over C",{file:"index.html",gen:gen(ut),tag:"span",ppmId:target(ut,"<span"),props:{width:"45px"}}));
  await undo("undo","undo: C after D rewrote it (cannot undo)",c1.json?.data?.undoId);
  await undo("undo","undo: C again (forgotten)",c1.json?.data?.undoId);
  // A file edited by hand since: the whole file differs but the span is intact.
  ut=readFileSync(dir+"undo/index.html","utf8");
  const e1=rec(await edit("undo","undo setup: edit E",{file:"index.html",gen:gen(ut),tag:"h1",ppmId:target(ut,"<h1>"),props:{width:"55px"}}));
  writeFileSync(dir+"undo/index.html",readFileSync(dir+"undo/index.html","utf8").replace("<title>Edit</title>","<title>Hand edited</title>"));
  await undo("undo","undo: E after an unrelated hand edit",e1.json?.data?.undoId);
  // A file that went away.
  ut=readFileSync(dir+"undo/index.html","utf8");
  put("undo","other.html",PAGE);
  const f1=rec(await edit("undo","undo setup: edit F in other.html",{file:"other.html",gen:gen(PAGE),tag:"div",ppmId:byId(PAGE),props:{width:"66px"}}));
  rmSync(dir+"undo/other.html");
  await undo("undo","undo: F after its file was deleted",f1.json?.data?.undoId);
  // BOM preserved by undo.
  seed("undobom","﻿"+PAGE);
  const b2=rec(await edit("undobom","undo setup: BOM edit",{file:"index.html",gen:gen(PAGE),tag:"div",ppmId:byId(PAGE),props:{width:"7px"}}));
  await undo("undobom","undo: BOM file",b2.json?.data?.undoId);
  // An edit does not undo in another design.
  seed("undoother");
  const g2=rec(await edit("undo","undo setup: edit G",{file:"index.html",gen:gen(readFileSync(dir+"undo/index.html","utf8")),tag:"p",ppmId:target(readFileSync(dir+"undo/index.html","utf8"),"<p style=\"color: red"),props:{width:"2px"}}));
  await undo("undoother","undo: an id from another design",g2.json?.data?.undoId);
  await undo("undo","undo: G in its own design",g2.json?.data?.undoId);
  // Undo is rate limited with the edits.
  const h1=rec(await edit("undo","undo setup: edit H",{file:"index.html",gen:gen(readFileSync(dir+"undo/index.html","utf8")),tag:"div",ppmId:byId(readFileSync(dir+"undo/index.html","utf8")),props:{width:"88px"}},{wait:false}));
  await undo("undo","undo: right after a write is not rate limited",h1.json?.data?.undoId);

  // ---- thirty writes a minute ----
  seed("limit");
  for(let i=0;i<31;i++){
    const lt=readFileSync(dir+"limit/index.html","utf8");
    const res=await call("POST",D+"/limit/style",{body:{file:"index.html",gen:gen(lt),tag:"div",ppmId:byId(lt),props:{width:(i+1)+"px"}}});
    if(i>=28)step("limit: write "+(i+1),res,"limit");else log.push({name:"limit: write "+(i+1),status:res.status});
    await sleep(520);
  }
  return log;
}

const logs=[];
try{for(const side of sides)logs.push(await run(side));}
catch(e){for(const f of ["/scratch/rust.log"])try{console.log("--- "+f+"\n"+readFileSync(f,"utf8").slice(-3000));}catch{}throw e;}
const [ts,rs]=logs;
assert.equal(ts.length,rs.length);
let failures=0;
const firstDiff=(a,b,path="")=>{
  if(JSON.stringify(a)===JSON.stringify(b)||(typeof a!=="object"||typeof b!=="object"||!a||!b)&&a===b)return null;
  if(a&&b&&typeof a==="object"&&typeof b==="object"){for(const k of new Set([...Object.keys(a),...Object.keys(b)])){const d=firstDiff(a[k],b[k],path+"."+k);if(d)return d;}return null;}
  return path+": ts="+JSON.stringify(a)?.slice(0,700)+" rs="+JSON.stringify(b)?.slice(0,700);
};
for(let i=0;i<ts.length;i++){
  try{assert.deepEqual(rs[i],ts[i]);console.log("PASS",ts[i].name);}
  catch(e){
    failures++;
    console.log("FAIL",ts[i].name);
    console.log("  "+firstDiff(ts[i],rs[i]));
  }
}
if(failures){console.log(failures+" paired checks differ");process.exit(1);}
console.log("all "+ts.length+" paired checks match");
