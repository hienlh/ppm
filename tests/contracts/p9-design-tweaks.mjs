// Paired fixture: the design tweaks panel's routes (GET/POST tweaks), TS reference vs Rust.
// Every step's status, normalised body and the files left on disk must match.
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
  sides.push({name,port,base:"http://127.0.0.1:"+port,token,path:"/tmp/tweak-"+port,outside:"/tmp/tweak-outside-"+port,auth:{Authorization:"Bearer "+token,"Content-Type":"application/json"}});
}
const gen=text=>createHash("sha256").update(text.replace(/^﻿/,"")).digest("hex").slice(0,16);
const normalise=v=>{
  if(typeof v==="string")return v.replaceAll("/tmp/tweak-"+sides[0].port,"<project>").replaceAll("/tmp/tweak-"+sides[1].port,"<project>").replace(/\b\d{8}-\d{6}-[0-9a-f]{4}\b/g,"<version>");
  if(Array.isArray(v))return v.map(normalise);
  if(v&&typeof v==="object")return Object.fromEntries(Object.entries(v).map(([k,x])=>[k,k==="undoId"&&typeof x==="string"?"<undoId>":normalise(x)]));
  return v;
};
function disk(dir){
  const out={};
  const walk=(d,rel)=>{
    for(const n of readdirSync(d).sort()){
      const p=d+"/"+n,st=lstatSync(p);
      if(st.isSymbolicLink())out[rel+n]="->";
      else if(st.isDirectory()){if(n==="history"||n===".design")continue;walk(p,rel+n+"/");}
      else out[rel+n]=readFileSync(p).toString("latin1");
    }
  };
  walk(dir,"");
  return out;
}
function history(dir){
  const h=dir+"/.design/history";
  if(!existsSync(h))return [];
  return readdirSync(h).map(id=>[id,JSON.parse(readFileSync(h+"/"+id+"/meta.json","utf8"))]).sort((a,b)=>a[1].createdAt<b[1].createdAt?-1:1).map(([id,m])=>({reason:m.reason,fileCount:m.fileCount,bytes:m.bytes,treeHash:m.treeHash}));
}

const COLOR={id:"accent",label:"Accent",type:"color",var:"--accent",default:"#112233"};
const RANGE={id:"radius",label:"Radius",type:"range",var:"--radius",min:0,max:32,step:1,unit:"px",default:12};
const SELECT={id:"font",label:"Heading font",type:"select",var:"--font",options:[{label:"Sans",value:"Inter, sans-serif"},{label:"Mono",value:"monospace"},{label:"Calc",value:"calc(1px + 2px)"}],default:"monospace"};
const HTML=(head="",body="<p>hi</p>")=>"<!doctype html>\n<html><head><title>T</title>"+head+"</head><body>"+body+"</body></html>\n";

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
  const step=(name,res,slug)=>{
    log.push({name,status:res.status,body:normalise(res.json??res.text),...(slug?{disk:disk(dir+slug),history:history(dir+slug)}:{})});
    return res;
  };
  const put=(slug,rel,data)=>{mkdirSync((dir+slug+"/"+rel).replace(/\/[^/]*$/,""),{recursive:true});writeFileSync(dir+slug+"/"+rel,data);};
  const read=(slug,f="index.html")=>readFileSync(dir+slug+"/"+f,"utf8");
  const make=(slug,{html=HTML(),tweaks=[COLOR,RANGE,SELECT],css={},manifest}={})=>{
    put(slug,"index.html",html);
    for(const [f,t] of Object.entries(css))put(slug,f,t);
    put(slug,"design.json",manifest??JSON.stringify({title:slug,createdAt:"2026-01-01T00:00:00.000Z",tweaks}));
  };
  const gens=(slug,files=["index.html"])=>Object.fromEntries(files.map(f=>[f,gen(read(slug,f))]));
  const get=async(name,slug)=>step(name,await call("GET",D+"/"+slug+"/tweaks"),null);
  let wait=false;
  const post=async(name,slug,body,{keep=false}={})=>{
    if(wait)await sleep(600);
    const res=await call("POST",D+"/"+slug+"/tweaks",{body});
    step(name,res,slug);
    wait=res.status===200&&res.json?.data?.undoId!=null;
    return res;
  };
  const posts=async(name,slug,values,{files=["index.html"],entry="index.html",extra}={})=>post(name,slug,{entry,gens:gens(slug,files),values,...extra});

  rmSync(side.path,{recursive:true,force:true});rmSync(side.outside,{recursive:true,force:true});
  mkdirSync(side.path,{recursive:true});mkdirSync(side.outside,{recursive:true});
  {const pr=await call("POST","/api/projects",{body:{name:"studio",path:side.path}});assert(pr.status<300,side.name+" "+pr.status+" "+pr.text);}
  mkdirSync(dir,{recursive:true});

  // ---- GET ----
  step("get: unknown project",await call("GET","/api/project/ghost/designs/x/tweaks"));
  step("get: unknown design",await call("GET",D+"/nope/tweaks"));
  step("get: bad slug",await call("GET",D+"/Bad_Slug/tweaks"));
  step("post: unknown project",await call("POST","/api/project/ghost/designs/x/tweaks",{body:{}}));
  step("put: not a route",await call("PUT",D+"/nope/tweaks",{body:{}}));
  make("plain");
  await get("get: three valid tweaks","plain");
  make("none",{tweaks:undefined});await get("get: no tweaks key","none");
  make("nomanifest");rmSync(dir+"nomanifest/design.json");await get("get: no design.json","nomanifest");
  make("brokenmanifest",{manifest:"not json {"});await get("get: broken design.json","brokenmanifest");
  make("arraymanifest",{manifest:"[]"});await get("get: array design.json","arraymanifest");
  make("bommanifest",{manifest:"﻿"+JSON.stringify({title:"bom",tweaks:[COLOR]})});await get("get: BOM design.json","bommanifest");
  make("bigmanifest",{manifest:JSON.stringify({title:"big",tweaks:[COLOR],pad:"x".repeat(256*1024)})});await get("get: design.json over 256 KiB","bigmanifest");
  make("badutf8");writeFileSync(dir+"badutf8/design.json",Buffer.from([0x7b,0xff,0x7d]));await get("get: design.json not UTF-8","badutf8");
  make("linkmanifest");rmSync(dir+"linkmanifest/design.json");writeFileSync(side.outside+"/m.json",JSON.stringify({tweaks:[COLOR]}));symlinkSync(side.outside+"/m.json",dir+"linkmanifest/design.json");await get("get: design.json is a symlink","linkmanifest");
  make("dirmanifest");rmSync(dir+"dirmanifest/design.json");mkdirSync(dir+"dirmanifest/design.json");await get("get: design.json is a folder","dirmanifest");
  make("notarray",{tweaks:{id:"x"}});await get("get: tweaks is an object","notarray");
  make("nullt",{manifest:'{"tweaks":null}'});await get("get: tweaks is null","nullt");
  const bad=[
    5,"x",null,[],{},{id:"a b",label:"x",var:"--a",type:"color",default:"#fff"},{id:"ok",label:"",var:"--a",type:"color",default:"#fff"},{id:"ok",label:"x",var:"a",type:"color",default:"#fff"},
    {id:"ok",label:"x",var:"--a",type:"nope"},{id:"ok",label:"x",var:"--a",type:"color",default:"#ff"},{id:"ok",label:"x",var:"--a",type:"color",default:"red"},
    {id:"ok",label:"x",var:"--a",type:"color",default:"#fff",file:"../x.css"},{id:"ok",label:"x",var:"--a",type:"color",default:"#fff",file:null},{id:"ok",label:"x",var:"--a",type:"color",default:"#fff",file:"a.txt"},
    {id:"r1",label:"x",var:"--r1",type:"range",min:5,max:1,step:1,default:3},{id:"r2",label:"x",var:"--r2",type:"range",min:0,max:10,step:0,default:3},{id:"r3",label:"x",var:"--r3",type:"range",min:0,max:10,step:1,unit:"pt",default:3},
    {id:"r4",label:"x",var:"--r4",type:"range",min:0,max:10,step:1,default:11},{id:"r5",label:"x",var:"--r5",type:"range",min:"0",max:10,step:1,default:3},{id:"r6",label:"x",var:"--r6",type:"range",min:0,max:1e21,step:1,default:3},
    {id:"r7",label:"x",var:"--r7",type:"range",min:0,max:0.00001,step:1,default:0},{id:"r8",label:"x",var:"--r8",type:"range",min:0,max:10,step:1,default:"abc"},
    {id:"s1",label:"x",var:"--s1",type:"select"},{id:"s2",label:"x",var:"--s2",type:"select",options:[]},{id:"s3",label:"x",var:"--s3",type:"select",options:[{label:"a",value:"url(x)"}],default:"url(x)"},
    {id:"s4",label:"x",var:"--s4",type:"select",options:[{label:"a",value:"a"},{label:"b",value:"a"}],default:"a"},{id:"s5",label:"x",var:"--s5",type:"select",options:[{label:"a",value:"a"}],default:"b"},
    {id:"s6",label:"x",var:"--s6",type:"select",options:[{label:"",value:"a"}],default:"a"},{id:"s7",label:"x",var:"--s7",type:"select",options:[{label:"a",value:"a/*b"}],default:"a/*b"},
    {id:"s8",label:"x",var:"--s8",type:"select",options:[{label:"a",value:"(a"}],default:"(a"},{id:"s9",label:"x",var:"--s9",type:"select",options:[{label:"a",value:"a;b"}],default:"a;b"},
    {id:"s10",label:"x",var:"--s10",type:"select",options:[{label:"a",value:" a"}],default:" a"},{id:"s11",label:"x",var:"--s11",type:"select",options:[{label:"a",value:"x".repeat(65)}],default:"x"},
    {id:"s12",label:"x",var:"--s12",type:"select",options:[{label:"a",value:"var(--x)"},{label:"b",value:"rgb(1, 2, 3)"},{label:"c",value:"((1))"}],default:"var(--x)"},
    {id:"s13",label:"x",var:"--s13",type:"select",options:Array.from({length:13},(_, i)=>({label:"o"+i,value:"v"+i})),default:"v0"},
  ];
  make("badtweaks",{tweaks:bad});await get("get: every kind of bad entry","badtweaks");
  const good=[
    {id:"g1",label:"  Spaced\t\tlabel\u0001 \n x  ",var:"--g1",type:"color",default:"#abcdef12"},{id:"g2",label:"y".repeat(80),var:"--g2",type:"color",default:"#FFF"},
    {id:"g3",label:"Range unit",var:"--g3",type:"range",min:-5.5,max:100,step:0.25,unit:"%",default:"50.5px"},{id:"g4",label:"Range string default",var:"--g4",type:"range",min:0,max:10,step:1,unit:"",default:"  7abc"},
    {id:"g5",label:"Range null unit",var:"--g5",type:"range",min:-0,max:10,step:1,unit:null,default:0},{id:"g6",label:"Range deg",var:"--g6",type:"range",min:0,max:360,step:15,unit:"deg",default:180,file:"theme.css"},
    {id:"g7",label:"Sel",var:"--g7",type:"select",options:[{label:" A  b ",value:"a b"},{label:"B",value:"HSL(1, 2%, 3%)"},{label:"C",value:"min(1px,2px)"}],default:"a b",file:"sub/page.html"},
    {id:"g1",label:"dup id",var:"--dup1",type:"color",default:"#fff"},{id:"dupvar",label:"dup var",var:"--g1",type:"color",default:"#fff"},
  ];
  make("goodtweaks",{tweaks:good});await get("get: unusual valid entries","goodtweaks");
  make("many",{tweaks:Array.from({length:30},(_, i)=>({id:"t"+i,label:"T"+i,var:"--t"+i,type:"color",default:"#fff"}))});await get("get: more than 24 tweaks","many");
  make("dupkeys",{manifest:'{"tweaks":[{"id":"a","label":"first","label":"second","var":"--a","type":"color","default":"#fff","default":"#000"}]}'});await get("get: duplicate keys keep the last value","dupkeys");

  // ---- POST: validation (nothing is written) ----
  make("v");
  const base={entry:"index.html",gens:gens("v"),values:{"--accent":"#ffffff"}};
  for(const [name,raw] of [["array","[]"],["string",'"x"'],["null","null"],["bad json","{"],["empty",""]])step("post refused: body "+name,await call("POST",D+"/v/tweaks",{raw}),"v");
  for(const [name,over] of [
    ["entry missing",{entry:undefined}],["entry not html",{entry:"a.css"}],["entry traversal",{entry:"../index.html"}],["entry number",{entry:5}],
    ["gens missing",{gens:undefined}],["gens array",{gens:[]}],["gens bad gen",{gens:{"index.html":"zz"}}],["gens number",{gens:{"index.html":5}}],["gens long key",{gens:{["a".repeat(513)]:"0".repeat(16)}}],
    ["gens 65 keys",{gens:Object.fromEntries(Array.from({length:65},(_, i)=>["f"+i,"0".repeat(16)]))}],
    ["values missing",{values:undefined}],["values array",{values:[]}],["values empty",{values:{}}],["values 25",{values:Object.fromEntries(Array.from({length:25},(_, i)=>["--v"+i,"#fff"]))}],
    ["value number",{values:{"--accent":5}}],["value name bad",{values:{accent:"#fff"}}],["value name long",{values:{["--"+"a".repeat(60)]:"#fff"}}],["value name unicode",{values:{["--é"+"a".repeat(70)]:"#fff"}}],
    ["not a tweak",{values:{"--ghost":"#fff"}}],["color bad",{values:{"--accent":"red"}}],["range out",{values:{"--radius":"40px"}}],["range unit",{values:{"--radius":"10"}}],["range text",{values:{"--radius":"1e3px"}}],
    ["select unknown",{values:{"--font":"serif"}}],["select calc ok shape",{values:{"--font":"calc(1px + 2px)"}}],
  ])step("post refused: "+name,await call("POST",D+"/v/tweaks",{body:{...base,...over}}),"v");
  step("post: unknown design",await call("POST",D+"/nope/tweaks",{body:base}));
  step("post: unknown entry file",await call("POST",D+"/v/tweaks",{body:{...base,entry:"other.html"}}),"v");
  wait=true;

  // ---- POST: where the value goes ----
  make("excl",{html:HTML("<style>:root{--accent:#000;--radius:4px}\nbody{margin:0}</style>"),tweaks:[COLOR,RANGE,SELECT]});
  await posts("replace in an exclusive :root","excl",{"--accent":"#ff8800"});
  await posts("replace two in one block","excl",{"--accent":"#010203","--radius":"9px"});
  await posts("same value writes nothing (no snapshot, undoId null)","excl",{"--accent":"#010203"});
  make("shared",{html:HTML("<style>:root, .dark{--accent:#111}\n.x{color:red}</style>")});
  await posts("shared selector appends a new :root","shared",{"--accent":"#222222"});
  make("html-sel",{html:HTML("<style>html{--accent:#111}</style>")});
  await posts("html selector is exclusive","html-sel",{"--accent":"#333333"});
  make("absent",{html:HTML("<style>.a{color:red}</style>")});
  await posts("absent: appended to the last stylesheet","absent",{"--accent":"#444444","--radius":"3px"});
  make("nostyle");
  await posts("no stylesheet: <style> at the end of head","nostyle",{"--accent":"#555555"});
  make("nostyle-crlf",{html:HTML("","<p>x</p>").replaceAll("\n","\r\n")});
  await posts("no stylesheet, CRLF page","nostyle-crlf",{"--accent":"#666666"});
  make("nohead",{html:"<p>bare</p>\n"});
  await posts("no head at all","nohead",{"--accent":"#777777"});
  make("nohead-doctype",{html:"<!DOCTYPE html>\n<p>bare</p>\n"});
  await posts("doctype only","nohead-doctype",{"--accent":"#777777"});
  make("headopen",{html:"<!doctype html><html><head><title>t</title><body><p>x</p>"});
  await posts("head never closed","headopen",{"--accent":"#888888"});
  make("order",{html:HTML("<style>.a{}</style>"),tweaks:[COLOR,RANGE,SELECT]});
  await posts("values keep the request's order","order",{"--radius":"5px","--accent":"#999999","--font":"Inter, sans-serif"});
  await posts("integer-like and other keys","order",{"--font":"monospace","--accent":"#aaaaaa"});

  // ---- linked stylesheets and the cascade ----
  make("linked",{html:HTML('<link rel="stylesheet" href="theme.css"><style>.i{}</style>'),css:{"theme.css":":root{--accent:#123456}\n"}});
  await posts("linked file wins in cascade order","linked",{"--accent":"#654321"},{files:["index.html","theme.css"]});
  make("linked-late",{html:HTML('<style>:root{--accent:#111}</style><link rel="stylesheet" href="theme.css">'),css:{"theme.css":".z{}\n"}});
  await posts("later linked file gets the appended block","linked-late",{"--accent":"#222222"},{files:["index.html","theme.css"]});
  make("file-pref",{html:HTML('<link rel="stylesheet" href="a.css"><link rel="stylesheet" href="b.css">'),css:{"a.css":".a{}\n","b.css":".b{}\n"},tweaks:[{...COLOR,file:"a.css"},RANGE]});
  await posts("a tweak's own file is preferred","file-pref",{"--accent":"#333333","--radius":"2px"},{files:["index.html","a.css","b.css"]});
  make("stale",{html:HTML('<link rel="stylesheet" href="theme.css">'),css:{"theme.css":":root{--accent:#111}"}});
  await post("stale: entry gen","stale",{entry:"index.html",gens:{"index.html":"0".repeat(16),"theme.css":gen(read("stale","theme.css"))},values:{"--accent":"#fff"}});
  await post("stale: linked gen","stale",{entry:"index.html",gens:{"index.html":gen(read("stale")),"theme.css":"0".repeat(16)},values:{"--accent":"#fff"}});
  await post("stale: gen missing for a linked file","stale",{entry:"index.html",gens:{"index.html":gen(read("stale"))},values:{"--accent":"#fff"}});
  await post("stale: extra gens are ignored","stale",{entry:"index.html",gens:{"index.html":gen(read("stale")),"theme.css":gen(read("stale","theme.css")),"other.css":"0".repeat(16)},values:{"--accent":"#fff"}});
  make("bomcss",{html:HTML('<link rel="stylesheet" href="theme.css">'),css:{"theme.css":"﻿:root{--accent:#111}\r\n"}});
  await posts("BOM and CRLF stylesheet","bomcss",{"--accent":"#222222"},{files:["index.html","theme.css"]});
  make("query",{html:HTML('<link rel="stylesheet" href="theme%20x.css?v=2#frag">'),css:{"theme x.css":":root{--accent:#111}"}});
  await posts("percent-encoded href with query","query",{"--accent":"#222222"},{files:["index.html","theme x.css"]});
  make("badhref",{html:HTML('<link rel="stylesheet" href="%E0%A4%A.css"><link rel="stylesheet" href="https://cdn.example/x.css"><link rel="stylesheet" href="//cdn/x.css"><link rel="stylesheet" href="/abs.css"><link rel="stylesheet" href="#x.css"><link rel="stylesheet" href="missing.css"><link rel="stylesheet" href="notcss.txt"><link rel="stylesheet" href="../../etc/x.css"><style>.a{}</style>')});
  await posts("hrefs that are not part of the cascade","badhref",{"--accent":"#222222"});
  make("flags",{html:HTML('<link rel="alternate stylesheet" href="alt.css"><link rel="stylesheet" href="dis.css" disabled><link rel="STYLESHEET  preload" href="up.css"><style type="text/less">:root{--accent:#bad}</style><style type=" TEXT/CSS ">:root{--accent:#111}</style><template><style>:root{--accent:#tpl}</style></template>'),css:{"alt.css":":root{--accent:#a}","dis.css":":root{--accent:#d}","up.css":".u{}\n"}});
  await posts("alternate, disabled, template and non-css styles","flags",{"--accent":"#222222"},{files:["index.html","up.css"]});
  make("media",{html:HTML('<style media="print">:root{--accent:#111}</style>')});
  await posts("refused: media-limited sheet","media",{"--accent":"#222222"});
  make("media2",{html:HTML('<style media="ALL">:root{--accent:#111}</style><style media=" all ">.b{}</style>')});
  await posts("media=all is unconditional","media2",{"--accent":"#222222"});
  make("atrule",{html:HTML('<style>@media (min-width:1px){:root{--accent:#111}}</style>')});
  await posts("refused: inside an at-rule","atrule",{"--accent":"#222222"});
  make("layer",{html:HTML('<style>@layer base{html{--accent:#111}}\n@supports (a:b){:root{--accent:#222}}</style>')});
  await posts("refused: inside @supports (last wins)","layer",{"--accent":"#333333"});
  make("imp",{html:HTML('<style>:root{--accent:#111 ! important}</style>')});
  await posts("refused: !important","imp",{"--accent":"#222222"});
  make("imp2",{html:HTML('<style>:root{--accent:#111 !IMPORTANT;--radius:1px}</style>')});
  await posts("refused: !important (other tweak is fine)","imp2",{"--radius":"2px","--accent":"#222222"});
  make("unclean",{html:HTML('<style>.a{}/* open')});
  await posts("refused: stylesheet does not end cleanly","unclean",{"--accent":"#222222"});
  make("unclean2",{html:HTML('<style>:root,.d{--accent:#111} .a{color:"x</style>')});
  await posts("refused: unclean after a shared rule","unclean2",{"--accent":"#222222"});
  writeFileSync(dir+"tokens.css",":root{--accent:#999}\n");
  make("shared-tokens",{html:HTML('<link rel="stylesheet" href="../tokens.css"><style>.a{}</style>')});
  await posts("refused: set last in the shared tokens.css","shared-tokens",{"--accent":"#222222"});
  make("shared-tokens2",{html:HTML('<link rel="stylesheet" href="../tokens.css"><style>:root{--accent:#111}</style>')});
  await posts("shared tokens.css before the design's own :root","shared-tokens2",{"--accent":"#222222"},{files:["index.html"]});
  make("shared-tokens3",{html:HTML('<link rel="stylesheet" href="../tokens.css">'),tweaks:[RANGE]});
  await posts("shared tokens.css is read but its gen is not asked","shared-tokens3",{"--radius":"2px"},{files:["index.html"]});
  mkdirSync(dir+"systems/app/kit",{recursive:true});writeFileSync(dir+"systems/app/kit/a.css",":root{--radius:1px}\n");
  make("sys",{html:HTML('<link rel="stylesheet" href="../systems/app/kit/a.css">'),tweaks:[RANGE]});
  await posts("refused: set last in a systems/<id> file","sys",{"--radius":"2px"});
  make("sys2",{html:HTML('<link rel="stylesheet" href="../systems/app/kit/a.css"><link rel="stylesheet" href="../systems/Bad_Id/x.css"><link rel="stylesheet" href="../systems/app/.hidden.css"><link rel="stylesheet" href="../systems/app"><link rel="stylesheet" href="../systems/app/kit/missing.css"><style>.a{}</style>'),tweaks:[COLOR]});
  await posts("systems aliases that do not resolve are skipped","sys2",{"--accent":"#222222"});
  make("dup-link",{html:HTML('<link rel="stylesheet" href="t.css"><link rel="stylesheet" href="./t.css"><style>.a{}</style>'),css:{"t.css":":root{--accent:#111}"}});
  await posts("the same file linked twice","dup-link",{"--accent":"#222222"},{files:["index.html","t.css"]});
  make("self-link",{html:HTML('<link rel="stylesheet" href="index.html.css">'),css:{"index.html.css":".a{}"}});
  await posts("linked file named like the page","self-link",{"--accent":"#222222"},{files:["index.html","index.html.css"]});
  const many=Array.from({length:34},(_, i)=>'<link rel="stylesheet" href="s'+i+'.css">').join("");
  make("manylinks",{html:HTML(many),css:Object.fromEntries(Array.from({length:34},(_, i)=>["s"+i+".css",".s"+i+"{}\n"]))});
  await posts("only 32 linked stylesheets are considered","manylinks",{"--accent":"#222222"},{files:["index.html",...Array.from({length:34},(_, i)=>"s"+i+".css")].slice(0,33)});
  make("badcss",{html:HTML('<link rel="stylesheet" href="bad.css">')});writeFileSync(dir+"badcss/bad.css",Buffer.from([0x3a,0xff]));
  await posts("linked file that is not UTF-8","badcss",{"--accent":"#222222"});
  make("linkcss",{html:HTML('<link rel="stylesheet" href="l.css"><style>.a{}</style>')});writeFileSync(side.outside+"/l.css",":root{--accent:#111}");symlinkSync(side.outside+"/l.css",dir+"linkcss/l.css");
  await posts("symlinked stylesheet is not in the cascade","linkcss",{"--accent":"#222222"});
  make("sub",{html:HTML('<link rel="stylesheet" href="css/a.css">'),css:{"css/a.css":":root{--accent:#111}"}});put("sub","pages/p.html",HTML('<link rel="stylesheet" href="../css/a.css">'));
  await posts("entry in a sub folder","sub",{"--accent":"#222222"},{files:["pages/p.html","css/a.css"],entry:"pages/p.html"});
  make("svgstyle",{html:'<!doctype html><html><head></head><body><svg><style>:root{--accent:#111}</style></svg></body></html>'});
  await posts("a <style> inside svg","svgstyle",{"--accent":"#222222"});
  make("unclosed-style",{html:'<!doctype html><html><head><style>:root{--radius:1px}'});
  await posts("style without an end tag","unclosed-style",{"--radius":"3px"});
  make("selectval",{html:HTML("<style>:root{--font: serif ; --accent:#000 /* c */}</style>")});
  await posts("select and color with comments and spaces","selectval",{"--font":"Inter, sans-serif","--accent":"#123"});
  make("complex",{html:HTML('<style>@import url(data:text/css,:root{--accent:#bad});.a{background:url(x;y{}) }\n:root{content:"}";--accent:#111;--accent:#222}</style>')});
  await posts("strings, urls and a repeated declaration","complex",{"--accent":"#abcdef"});
  make("nested",{html:HTML('<style>:root{--radius:1px;.nested{--radius:9px}}</style>')});
  await posts("a nested rule is not a root declaration","nested",{"--radius":"2px"});
  make("braces",{html:HTML('<style>:root{--radius:{a:b};--accent:#111}</style>')});
  await posts("a brace block as a value","braces",{"--accent":"#222222"});
  make("unicode",{html:HTML('<style>/* 😀 é */\n:root{--accent:#111} </style><p>😀</p>')});
  await posts("astral characters before the block","unicode",{"--accent":"#222222"});

  // ---- undo, rate limit ----
  make("undo",{html:HTML('<link rel="stylesheet" href="t.css"><style>.a{}</style>'),css:{"t.css":":root{--accent:#111}\n"},tweaks:[COLOR,RANGE]});
  const r1=await posts("undo setup: write two files","undo",{"--accent":"#222222","--radius":"7px"},{files:["index.html","t.css"]});
  await sleep(600);
  const u=await call("POST",D+"/undo/undo",{body:{undoId:r1.json?.data?.undoId}});
  step("undo of a tweak commit",u,"undo");
  wait=false;
  make("limit",{html:HTML("<style>:root{--radius:0px}</style>"),tweaks:[RANGE]});
  const l1=await post("rate: first write","limit",{entry:"index.html",gens:gens("limit"),values:{"--radius":"1px"}});
  wait=false;
  await post("rate: second write within 500 ms","limit",{entry:"index.html",gens:gens("limit"),values:{"--radius":"2px"}});
  await sleep(600);
  await post("rate: a limited write cost nothing","limit",{entry:"index.html",gens:gens("limit"),values:{"--radius":"3px"}});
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
  catch(e){failures++;console.log("FAIL",ts[i].name);console.log("  "+firstDiff(ts[i],rs[i]));}
}
const dist={};for(const e of ts)dist[e.status]=(dist[e.status]||0)+1;console.log("TS status distribution",JSON.stringify(dist));
if(process.env.TWEAK_VERBOSE)for(const e of ts)console.log("  ",e.status,e.name,JSON.stringify(e.body).slice(0,160));
if(failures){console.log(failures+" paired checks differ");process.exit(1);}
console.log("all "+ts.length+" paired checks match");
