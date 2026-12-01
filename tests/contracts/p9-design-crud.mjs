// Paired fixture: project design list / read / create / rename / delete, TS reference vs Rust.
// Both servers run the same scenario on identical scratch projects; every step's status, normalised
// body and (where a step writes) the files left on disk must match. Hand-made designs pin the
// tolerant manifest rules (dates, entry, variants, oversized or broken design.json), the rewrite of
// design.json must be byte-identical, and delete must take the design's share links with it.
import assert from "node:assert/strict";
import {mkdirSync,writeFileSync,readFileSync,readdirSync,existsSync,symlinkSync,utimesSync,lstatSync,rmSync,readlinkSync} from "node:fs";
import {createHash} from "node:crypto";
import {execFileSync} from "node:child_process";
import {Database} from "bun:sqlite";

const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const T0=Date.now();
const VERSION="20261201-080000-abcd";

const INDEX="<!doctype html><html><head><title>S</title></head><body>hello</body></html>\n";
// Every shape of value JSON.stringify prints differently from a naive writer: numbers, key order,
// escapes, empty containers, repeated keys and integer-like keys.
const MANUAL=`{
  "tweaks": [{"id":"accent","type":"color","default":"#4f46e5","name":"Accent colour","list":[1.0,2.50,-0,1e21,1e-7,0.1,123456789012345680000,1E3,-1.5e-9,[],{}]}],
  "kind":"slides",
  "title":"  Manual   design\\t\\u0001x ",
  "3":"three","1":"one","b":{"z":1,"a":{"y":[true,false,null],"x":"\\u00e9\\u2028\\ud83d\\ude00\\u007f"},"1":0},
  "entry":"home.html","createdAt":"2026-01-02T03:04:05.678Z","updatedAt":"2026-03-04T05:06:07Z",
  "system":"app-a","showcaseFor":"app-a","dup":1,"dup":2,
  "escapes":"quote\\" back\\\\ nl\\n tab\\t bell\\u0007 del\\u007f",
  "bigint":12345678901234567890,"neg":-0.0,"exp":1.5E+30,"small":0.000001,"tiny":1.5e-7
}`;

const DATES=["2026-12-01T10:00:00.000Z","2026-12-01","2026-12-01T10:00","2026-12-01T10:00:00","2026-12-01 10:00:00","2026-12-01t10:00","2026-12-01T10:00:00+0700","2026-12-01T10:00:00+07:00",
  "2026-12-01 10:00:00 +07:00","2026-12-01T10:00:00z","2026-12-01Z","2026-12-01T24:00","2026-12-01T10:00:00.5","2026-12-01T10:00:00.123456Z","2026-1-1","2026-1","2026","2026-02-30",
  "2026-03-08T02:30:00","2026-03-08T03:30:00","2026-11-01T01:30:00","2026-11-01T02:30:00","2026-07-01T12:00:00","Dec 1, 2026","December 1, 2026 10:00 PM","1 Dec 2026 12:00 AM","Dec 1 2026 12:00 PM",
  "Tue, 01 Dec 2026 10:00:00 GMT","Tue Dec 01 2026 10:00:00 GMT+0700 (ICT)","Dec 1 2026 10:00:00 UTC+7","Dec 1 2026 10:00 EST","12/1/2026","12/1/26","12/1/99","12/1/49","12/1/50","2026/12/01 10:00",
  "12","Dec 1","2026 Dec 1","Mar 8 2026 02:30","Nov 1 2026 01:30","1/1/1900","12/31/9999","Jan 1 100","12/31/1883 11:00",
  "2026-13-01","2026-12-01T10Z","2026-12-01T10:00:00 +0700","2026-12-01T10:00:00+07","2026-12-01T25:00","20261201","Dec 32 2026","Dec 1 2026 13:00 PM","Dec 1 2026 Tue","not a date","-000000-01-01","+002026-12-01T00:00:00Z"];
const sides=[];
for(const [name,port,home,file,lookup] of [
  ["ts",process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rs",process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(lookup).get();
  db.close();
  sides.push({name,port,base:"http://127.0.0.1:"+port,token,path:"/tmp/crud-"+port,link:"/tmp/crud-link-"+port,outside:"/tmp/crud-outside-"+port,auth:{Authorization:"Bearer "+token,"Content-Type":"application/json"}});
}

// Times near "now" differ per server; everything else (the dates a manifest pins) must match.
function normalise(v){
  if(typeof v==="string"){
    if(/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(v)){
      const t=Date.parse(v);
      if(t>=T0-60000&&t<=Date.now()+3600000)return "<now>";
    }
    return v.replaceAll("/tmp/crud-"+sides[0].port,"<project>").replaceAll("/tmp/crud-"+sides[1].port,"<project>");
  }
  if(Array.isArray(v))return v.map(normalise);
  if(v&&typeof v==="object")return Object.fromEntries(Object.entries(v).map(([k,x])=>[k,normalise(x)]));
  return v;
}
const stamp=text=>text.replace(/("(?:createdAt|updatedAt)": ")(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z)(")/g,(m,a,t,c)=>{
  const ms=Date.parse(t);return a+(ms>=T0-60000&&ms<=Date.now()+3600000?"<now>":t)+c;
});

function seed(side){
  const d=side.path+"/designs";
  const put=(rel,text,mtime)=>{
    mkdirSync((d+"/"+rel).replace(/\/[^/]*$/,""),{recursive:true});
    writeFileSync(d+"/"+rel,text);
    if(mtime!==undefined)utimesSync(d+"/"+rel,mtime,mtime);
  };
  // Everything below is seeded after the empty-project steps (see run()).
  return {d,put};
}
function seedDesigns(side){
  const {d,put}=seed(side);
  const old=1609459200; // 2021-01-01
  put("tokens.css",":root{--x:1}");
  put("systems/app-a/system.json",JSON.stringify({label:"App A",root:"apps/a",platform:"mobile",builtFrom:{commit:"abcdef1",at:"2026-05-06T07:08:09.000Z"}}));
  put("systems/app-a/tokens.css",":root{--a:1}");
  put("systems/app-a/DESIGN.md","# a");
  put("systems/zeta/system.json",JSON.stringify({label:"  zeta   app ",root:"..",platform:"nope"}));
  put("systems/Beta/system.json","{}");
  put("systems/beta/system.json",'{"label":"beta","root":"\\\\win\\\\path","platform":"web"}');
  put("systems/ghost/readme.txt","no system.json: not an app");
  put("systems/abs/system.json",'{"label":"Abs","root":"/etc"}');
  put("systems/big/system.json",JSON.stringify({label:"x".repeat(70000)}));
  put("systems/lower/system.json",'{"label":"alpha"}');
  put("systems/upper/system.json",'{"label":"Alpha"}');
  put("systems/digits/system.json",'{"label":"10 apps"}');
  put("systems/digits2/system.json",'{"label":"9 apps"}');
  put("manual/home.html",INDEX,old);
  writeFileSync(d+"/manual/design.json",MANUAL);
  put("bare/index.html",INDEX,old+10);
  put("broken/index.html",INDEX,old+20);writeFileSync(d+"/broken/design.json","not json {");
  put("arraymanifest/index.html",INDEX,old+30);writeFileSync(d+"/arraymanifest/design.json","[]");
  put("bigmanifest/index.html",INDEX,old+40);writeFileSync(d+"/bigmanifest/design.json",JSON.stringify({title:"Big",pad:"x".repeat(300*1024)}));
  // A design.json the store cannot read as a manifest: TS replaces it with defaults on rename, Rust refuses.
  mkdirSync(side.outside,{recursive:true});
  writeFileSync(side.outside+"/manifest-target.json",'{"title":"Target","custom":1}');
  put("symlinkmanifest/index.html",INDEX,old+41);symlinkSync(side.outside+"/manifest-target.json",d+"/symlinkmanifest/design.json");
  put("localsymlink/index.html",INDEX,old+42);writeFileSync(d+"/localsymlink/real.json",'{"title":"Real","custom":2}');symlinkSync("real.json",d+"/localsymlink/design.json");
  put("danglingmanifest/index.html",INDEX,old+43);symlinkSync("missing.json",d+"/danglingmanifest/design.json");
  put("dirmanifest/index.html",INDEX,old+44);mkdirSync(d+"/dirmanifest/design.json");writeFileSync(d+"/dirmanifest/design.json/inner.txt","inner");
  const sized=n=>{const base=JSON.stringify({title:"Sized",pad:""});return JSON.stringify({title:"Sized",pad:"x".repeat(n-base.length)});};
  put("limitmanifest/index.html",INDEX,old+45);writeFileSync(d+"/limitmanifest/design.json",sized(256*1024));
  put("overlimitmanifest/index.html",INDEX,old+46);writeFileSync(d+"/overlimitmanifest/design.json",sized(256*1024+1));
  put("dates/index.html",INDEX,old+50);
  writeFileSync(d+"/dates/design.json",JSON.stringify({title:"Dates",createdAt:"garbage",updatedAt:"2026-12-01T10:00:00+07:00"}));
  put("dates2/index.html",INDEX,old+60);
  writeFileSync(d+"/dates2/design.json",JSON.stringify({title:"Dates 2",createdAt:"2026-02-30",updatedAt:"2022-06-07T08:09:10.1234567Z"}));
  put("dates3/index.html",INDEX,old+70);
  writeFileSync(d+"/dates3/design.json",JSON.stringify({title:"Dates 3",createdAt:"2023-04-05",updatedAt:"2023-04-05T24:00:00Z",kind:"nope"}));
  // The entry file's mtime wins over an older manifest timestamp, truncated to the millisecond.
  put("mtimewins/index.html",INDEX,1700000000.1239);
  writeFileSync(d+"/mtimewins/design.json",JSON.stringify({title:"Mtime wins",createdAt:"2020-01-01T00:00:00.000Z",updatedAt:"2020-01-01T00:00:00.000Z"}));
  put("entries/home.html",INDEX,old+80);
  writeFileSync(d+"/entries/design.json",JSON.stringify({title:"Entries",entry:"home.html",createdAt:"2020-02-01T00:00:00.000Z"}));
  for(const [i,e] of ["../x.html",".hidden.html","a b.html","x.txt","pages/home.html","a//b.html","-ok.htm"].entries()){
    put("badentry"+i+"/index.html",INDEX,old+90+i);
    writeFileSync(d+"/badentry"+i+"/design.json",JSON.stringify({title:"Bad entry "+i,entry:e,createdAt:"2020-03-01T00:00:00.000Z"}));
  }
  put("variants/index.html",INDEX,old+100);
  for(const f of ["b.html","c.html","d.htm","g.html"])put("variants/"+f,INDEX);
  symlinkSync("b.html",d+"/variants/f.html");
  writeFileSync(d+"/variants/design.json",JSON.stringify({title:"Variants",createdAt:"2020-04-01T00:00:00.000Z",variants:[
    {file:"b.html",label:"  Bold\n one "},{file:"index.html"},{file:"B.HTML"},{file:"c.html",label:"x".repeat(60)},"str",{file:""},{file:"../x.html"},
    {file:"d.htm",label:"D"},{file:"e.html"},{file:"f.html"},{file:"g.html"},{file:"a".repeat(120)+".html"},{file:"ctl\u0001"+"y".repeat(80)+".txt"}]}));
  put("variantsnolist/index.html",INDEX,old+110);
  writeFileSync(d+"/variantsnolist/design.json",JSON.stringify({title:"Not a list",createdAt:"2020-05-01T00:00:00.000Z",variants:{file:"b.html"}}));
  put("variantsubentry/pages/home.html",INDEX,old+120);
  put("variantsubentry/index.html",INDEX,old+120);
  writeFileSync(d+"/variantsubentry/design.json",JSON.stringify({title:"Sub entry",createdAt:"2020-05-02T00:00:00.000Z",entry:"pages/home.html",variants:[{file:"a.html"}]}));
  put("variantnotentry/index.html",INDEX,old+130);put("variantnotentry/a.html",INDEX);
  writeFileSync(d+"/variantnotentry/design.json",JSON.stringify({title:"Entry missing",createdAt:"2020-05-03T00:00:00.000Z",variants:[{file:"a.html",label:"A"}]}));
  put("showcase/index.html",INDEX,old+140);
  writeFileSync(d+"/showcase/design.json",JSON.stringify({title:"Showcase",createdAt:"2020-06-01T00:00:00.000Z",system:"systems",showcaseFor:"app-a"}));
  put("tie-a/index.html","a",old+200);writeFileSync(d+"/tie-a/design.json",JSON.stringify({title:"Tie A",createdAt:"2020-07-01T00:00:00.000Z",updatedAt:"2020-07-01T00:00:00.000Z"}));
  put("tie-b/index.html","b",old+200);writeFileSync(d+"/tie-b/design.json",JSON.stringify({title:"Tie B",createdAt:"2020-07-01T00:00:00.000Z",updatedAt:"2020-07-01T00:00:00.000Z"}));
  // Folders that are not designs, or must not be followed.
  mkdirSync(d+"/empty");
  put("onlyother/other.html",INDEX);
  put("Bad_Name/index.html",INDEX);put("UPPER/index.html",INDEX);put("-lead/index.html",INDEX);put("dot.name/index.html",INDEX);
  writeFileSync(d+"/afile","x");
  mkdirSync(side.outside,{recursive:true});
  writeFileSync(side.outside+"/keep.txt","keep");
  mkdirSync(side.outside+"/real/.design",{recursive:true});writeFileSync(side.outside+"/real/index.html",INDEX);
  symlinkSync(side.outside+"/real",d+"/linked");
  // A delete must not follow a link inside the design.
  put("withlink/index.html",INDEX,old+150);
  symlinkSync(side.outside+"/keep.txt",d+"/withlink/outside.txt");
  symlinkSync(side.outside,d+"/withlink/outsidedir");
  // An interrupted restore (swapping): the next locked operation must finish it first.
  const id="20261201-090000-beef";
  put("interrupted/index.html","OLD",old+160);put("interrupted/stale.html","stale");
  writeFileSync(d+"/interrupted/design.json",JSON.stringify({title:"Old title",createdAt:"2020-08-01T00:00:00.000Z"}));
  mkdirSync(d+"/interrupted/.design/tmp-"+id,{recursive:true});
  writeFileSync(d+"/interrupted/.design/tmp-"+id+"/index.html","RESTORED");
  writeFileSync(d+"/interrupted/.design/tmp-"+id+"/design.json",JSON.stringify({title:"Restored title",createdAt:"2020-08-02T00:00:00.000Z"}));
  writeFileSync(d+"/interrupted/.design/restore-journal.json",JSON.stringify({id,tmp:"tmp-"+id,phase:"swapping",names:["index.html","design.json"]})+"\n");
  // Share links for the delete scenario (a snapshot to pin).
  for(const slug of ["manual","bare"]){
    const history=d+"/"+slug+"/.design/history/"+VERSION;
    mkdirSync(history+"/files",{recursive:true});
    writeFileSync(history+"/meta.json",JSON.stringify({id:VERSION,createdAt:"2026-12-01T00:00:00.000Z",reason:"manual",fileCount:1,bytes:2,treeHash:"a".repeat(64)}));
    writeFileSync(history+"/files/index.html",INDEX);
  }
  // The same instant written every way the engine reads it; no offset means local time, so the zone matters.
  DATES.forEach((str,i)=>{put("dt-"+i+"/index.html",INDEX,old);writeFileSync(d+"/dt-"+i+"/design.json",JSON.stringify({title:"Date "+i,createdAt:str,updatedAt:str}));});
  ["Dec 1 2026","2026-12-01T10:00:00 +0700","12","2026-12-01T10:00:00","2026-12-01T10:00:00Z"].forEach((at,i)=>put("systems/dtsys-"+i+"/system.json",JSON.stringify({label:"Built "+i,builtFrom:{commit:"abcdef1",at}})));
  // 205 more, newest first by mtime, to see the cap of 200.
  for(let i=0;i<205;i++)put("many-"+String(i).padStart(3,"0")+"/index.html",INDEX,1800000000-i);
}
function tree(dir,rel=""){
  const out={};
  for(const n of readdirSync(dir).sort()){
    const p=dir+"/"+n,st=lstatSync(p);
    if(st.isSymbolicLink())out[rel+n]="->";
    else if(st.isDirectory())Object.assign(out,{[rel+n+"/"]:"dir"},tree(p,rel+n+"/"));
    else out[rel+n]=stamp(readFileSync(p,"utf8"));
  }
  return out;
}

// Every entry, with a content hash for files and the target for links, so "preserved" means byte for byte.
function snap(dir,rel=""){
  const out={};
  for(const n of readdirSync(dir).sort()){
    const p=dir+"/"+n,st=lstatSync(p);
    if(st.isSymbolicLink())out[rel+n]="-> "+readlinkSync(p);
    else if(st.isDirectory()){out[rel+n+"/"]="dir";Object.assign(out,snap(p,rel+n+"/"));}
    else out[rel+n]=createHash("sha256").update(readFileSync(p)).digest("hex")+":"+st.size;
  }
  return out;
}

async function run(side){
  const log=[];
  const call=async(method,url,{body,raw,headers=side.auth}={})=>{
    const res=await fetch(side.base+url,{method,headers,body:raw??(body===undefined?undefined:JSON.stringify(body))});
    const text=await res.text();
    let json=null;try{json=JSON.parse(text);}catch{}
    return {status:res.status,json,text};
  };
  const step=(name,res,extra)=>{
    log.push({name,status:res.status,body:normalise(res.json??res.text),...(extra!==undefined?{disk:extra}:{})});
    return res;
  };
  const D="/api/project/studio/designs";
  const post=(url,body)=>call("POST",url,{body});

  rmSync(side.path,{recursive:true,force:true});
  mkdirSync(side.path,{recursive:true});
  assert((await post("/api/projects",{name:"studio",path:side.path})).status<300);

  // ---- no designs folder yet ----
  step("list: no designs folder",await call("GET",D));
  step("get: no designs folder",await call("GET",D+"/nope"));
  step("unknown project: list",await call("GET","/api/project/ghost/designs"));
  step("unknown project: create",await post("/api/project/ghost/designs",{title:"x"}));
  step("unknown project: delete",await call("DELETE","/api/project/ghost/designs/x"));

  // ---- create: refusals change nothing (not even the designs folder) ----
  for(const [name,raw] of [["array","[]"],["string",'"x"'],["null","null"],["bad json","{"],["empty",""],["number","5"]])
    step("create refused: body "+name,await call("POST",D,{raw}));
  for(const [name,body] of [["no title",{}],["title number",{title:5}],["title blank",{title:" \t\n "}],["title controls only",{title:"\u0001\u0002"}],
      ["kind number",{title:"x",kind:5}],["kind null",{title:"x",kind:null}],["kind unknown",{title:"x",kind:"foo"}],
      ["system null",{title:"x",system:null}],["system number",{title:"x",system:5}],["system traversal",{title:"x",system:"../x"}],
      ["system reserved",{title:"x",system:"systems"}],["system upper",{title:"x",system:"App"}],["system undeclared",{title:"x",system:"ghost"}]])
    step("create refused: "+name,await post(D,body),{designs:existsSync(side.path+"/designs")});
  step("list: still nothing",await call("GET",D));

  // ---- create ----
  const created=[];
  const make=async(name,body)=>{
    const res=await post(D,body);
    const slug=res.json?.data?.slug;
    const r=step("create: "+name,res,slug&&existsSync(side.path+"/designs/"+slug)?tree(side.path+"/designs/"+slug):null);
    created.push(slug);
    await sleep(25);
    return r;
  };
  await make("plain",{title:"Landing page — v2"});
  await make("same title again",{title:"Landing page — v2"});
  await make("same title third",{title:"Landing page — v2",kind:"page"});
  await make("slides with markup",{title:"Đẹp & <b>Quote</b> \"x\" 'y'",kind:"slides"});
  await make("vietnamese",{title:"Trang chủ đẹp Đà Nẵng"});
  await make("symbols only",{title:"!!! ???"});
  await make("symbols only again",{title:"---"});
  await make("long title",{title:("Long title word ".repeat(12)).trim()});
  await make("long title again",{title:("Long title word ".repeat(12)).trim()});
  await make("hyphen at the cut",{title:"a".repeat(62)+" tail"});
  await make("hyphen at the cut again",{title:"a".repeat(62)+" tail"});
  await make("63 letters",{title:"b".repeat(63)});
  await make("63 letters again",{title:"b".repeat(63)});
  await make("controls and spaces",{title:"\u0001  Spaced\t\tout\u007f \n title  "});
  await make("emoji and math",{title:"😀 𝒳 ﬁne İstanbul ǅ"});
  await make("reserved word",{title:"Systems"});
  await make("title over 120 chars",{title:"é".repeat(130)});
  await make("explicit default app",{title:"Default app",system:"default"});
  await sleep(5);
  // The next ones need the declared apps and a legacy tokens.css, which the seed below adds.
  seedDesigns(side);
  await make("declared app",{title:"With app",system:"app-a"});
  await make("declared app, slides",{title:"With app slides",system:"app-a",kind:"slides"});
  await make("default app with tokens",{title:"Tokens default"});
  step("create refused: undeclared app (after seed)",await post(D,{title:"x",system:"ghost"}));
  step("create refused: app with no system.json",await post(D,{title:"x",system:"abs-missing"}));
  log.push({name:"created slugs",body:created});

  // ---- list and read ----
  const list=await call("GET",D);
  step("list: designs and apps",list);
  log.push({name:"list: count",body:list.json.data.designs.length});
  for(const slug of ["manual","bare","broken","arraymanifest","bigmanifest","dates","dates2","dates3","mtimewins","entries","badentry0","badentry4","badentry6",
      "variants","variantsnolist","variantsubentry","variantnotentry","showcase","tie-a","tie-b","interrupted","withlink","landing-page-v2","landing-page-v2-3","many-000"])
    step("get: "+slug,await call("GET",D+"/"+slug));
  for(const slug of ["linked","afile","empty","onlyother","ghost","BAD","Bad_Name","systems","a%2Fb","a%5Cb","a%00b","-lead","dot.name"])
    step("get refused: "+slug,await call("GET",D+"/"+slug));

  for(const id of ["app-a","default","zeta","beta","ghost","App","systems","big","ghost%2Fx","abs"])
    step("app: "+id,await call("GET",D+"/systems/"+id));
  step("apps: list",await call("GET",D+"/systems"));
  for(let i=0;i<DATES.length;i++)step("date: "+JSON.stringify(DATES[i]),await call("GET",D+"/dt-"+i));
  for(let i=0;i<5;i++)step("builtFrom date "+i,await call("GET",D+"/systems/dtsys-"+i));

  // ---- rename ----
  step("rename refused: array body",await call("PATCH",D+"/manual",{raw:"[]"}));
  step("rename refused: bad json",await call("PATCH",D+"/manual",{raw:"{"}));
  step("rename refused: no title",await call("PATCH",D+"/manual",{body:{}}));
  step("rename refused: blank title",await call("PATCH",D+"/manual",{body:{title:"  "}}));
  step("rename refused: title number",await call("PATCH",D+"/manual",{body:{title:5}}));
  step("rename refused: bad slug, no title",await call("PATCH",D+"/BAD",{body:{}}));
  step("rename refused: bad slug",await call("PATCH",D+"/BAD",{body:{title:"x"}}));
  step("rename refused: unknown design",await call("PATCH",D+"/ghost",{body:{title:"x"}}));
  step("rename refused: symlinked design",await call("PATCH",D+"/linked",{body:{title:"x"}}));
  step("rename refused: unknown project",await call("PATCH","/api/project/ghost/designs/manual",{body:{title:"x"}}));
  const before=tree(side.path+"/designs/manual");
  const manual=step("rename: manual design",await call("PATCH",D+"/manual",{body:{title:"  Renamed \t manual\u0001 title  "}}),tree(side.path+"/designs/manual"));
  log.push({name:"rename: only design.json changed",body:Object.keys(before).filter(k=>JSON.stringify(before[k])!==JSON.stringify(tree(side.path+"/designs/manual")[k]))});
  step("rename: again",await call("PATCH",D+"/manual",{body:{title:"é".repeat(130)}}),tree(side.path+"/designs/manual"));
  step("rename: broken manifest is refused",await call("PATCH",D+"/broken",{body:{title:"x"}}),tree(side.path+"/designs/broken"));
  step("rename: array manifest is refused",await call("PATCH",D+"/arraymanifest",{body:{title:"x"}}),tree(side.path+"/designs/arraymanifest"));
  step("rename: no manifest",await call("PATCH",D+"/bare",{body:{title:"Bare renamed"}}),tree(side.path+"/designs/bare"));
  step("rename: dates",await call("PATCH",D+"/dates",{body:{title:"Dates renamed"}}),tree(side.path+"/designs/dates"));
  step("rename: variants keep their list",await call("PATCH",D+"/variants",{body:{title:"Variants renamed"}}),tree(side.path+"/designs/variants"));
  step("rename: finishes an interrupted restore first",await call("PATCH",D+"/interrupted",{body:{title:"After restore"}}),tree(side.path+"/designs/interrupted"));
  assert.equal(readFileSync(side.path+"/designs/interrupted/index.html","utf8"),"RESTORED",side.name+": the interrupted restore was finished before the rename");
  assert(!existsSync(side.path+"/designs/interrupted/stale.html")&&!existsSync(side.path+"/designs/interrupted/.design/restore-journal.json"));
  assert.equal(JSON.parse(readFileSync(side.path+"/designs/interrupted/design.json","utf8")).title,"After restore");
  // ---- deviation: a design.json that cannot be read as a manifest is never rewritten ----
  side.deviations={};
  for(const slug of ["bigmanifest","overlimitmanifest","symlinkmanifest","localsymlink","danglingmanifest","dirmanifest"]){
    const dir=side.path+"/designs/"+slug,before=snap(dir),target=existsSync(side.outside+"/manifest-target.json")?readFileSync(side.outside+"/manifest-target.json","utf8"):null;
    const res=await call("PATCH",D+"/"+slug,{body:{title:"Renamed "+slug}});
    const after=snap(dir);
    side.deviations[slug]={status:res.status,error:res.json?.error,preserved:JSON.stringify(before)===JSON.stringify(after),
      outsideTarget:target===(existsSync(side.outside+"/manifest-target.json")?readFileSync(side.outside+"/manifest-target.json","utf8"):null),
      stillListed:(await call("GET",D+"/"+slug)).status};
  }
  // The limit is inclusive: exactly 256 KiB is a manifest like any other, so this one stays paired.
  step("rename: manifest of exactly 256 KiB",await call("PATCH",D+"/limitmanifest",{body:{title:"At the limit"}}));
  step("get: after rename",await call("GET",D+"/manual"));
  step("list: after renames",await call("GET",D));

  // ---- delete, share links, links inside the design ----
  const share=async(slug,label)=>{
    const r=await post(D+"/"+slug+"/shares",{version:VERSION,expiresAt:null,label});
    assert.equal(r.status,201,r.text);
    return r;
  };
  await share("manual","Client A");await share("manual","Client B");await share("bare","Other design");
  const count=async slug=>(await call("GET",D+"/"+slug+"/shares")).json?.data?.links?.length;
  log.push({name:"shares before delete",body:[await count("manual"),await count("bare")]});
  assert.deepEqual([await count("manual"),await count("bare")],[2,1]);
  step("delete refused: no confirm",await call("DELETE",D+"/manual"));
  step("delete refused: wrong confirm",await call("DELETE",D+"/manual?confirm=bare"));
  step("delete refused: empty confirm",await call("DELETE",D+"/manual?confirm="));
  step("delete refused: no confirm, unknown design",await call("DELETE",D+"/ghost"));
  step("delete refused: unknown design",await call("DELETE",D+"/ghost?confirm=ghost"));
  step("delete refused: bad slug",await call("DELETE",D+"/BAD?confirm=BAD"));
  step("delete refused: symlinked design",await call("DELETE",D+"/linked?confirm=linked"));
  log.push({name:"nothing changed by refusals",body:[await count("manual"),existsSync(side.path+"/designs/manual"),existsSync(side.outside+"/real/index.html")]});
  step("delete",await call("DELETE",D+"/manual?confirm=manual"));
  log.push({name:"delete: gone, siblings kept",body:[existsSync(side.path+"/designs/manual"),existsSync(side.path+"/designs/bare"),await count("bare")]});
  step("get: deleted",await call("GET",D+"/manual"));
  // A later design with the same slug must not inherit the old links.
  mkdirSync(side.path+"/designs/manual",{recursive:true});
  writeFileSync(side.path+"/designs/manual/index.html",INDEX);
  log.push({name:"same slug again: no inherited links",body:await count("manual")});
  assert.equal(await count("manual"),0,side.name+": a later design with the slug inherited the old links");
  assert.equal(await count("bare"),1);
  step("delete: design holding links to outside files",await call("DELETE",D+"/withlink?confirm=withlink"));
  log.push({name:"delete: outside files survive",body:[existsSync(side.outside+"/keep.txt"),readFileSync(side.outside+"/keep.txt","utf8"),existsSync(side.path+"/designs/withlink")]});
  assert.equal(readFileSync(side.outside+"/keep.txt","utf8"),"keep");
  for(const slug of created.filter(Boolean).slice(0,4))step("delete created: "+slug,await call("DELETE",D+"/"+slug+"?confirm="+slug));
  step("delete again",await call("DELETE",D+"/"+created[0]+"?confirm="+created[0]));
  step("list: at the end",await call("GET",D));

  // ---- app (design system) writes ----
  const S=D+"/systems";
  const sysTree=()=>tree(side.path+"/designs/systems");
  for(const [name,raw] of [["array","[]"],["string",'"x"'],["null","null"],["bad json","{"],["empty",""]])
    step("app create refused: body "+name,await call("POST",S,{raw}));
  for(const [name,body] of [["no label",{platform:"web"}],["label number",{label:5,platform:"web"}],["label blank",{label:" \t ",platform:"web"}],
      ["label controls",{label:"\u0001\u0002",platform:"web"}],["no platform",{label:"x"}],["platform unknown",{label:"x",platform:"desktop"}],
      ["platform upper",{label:"x",platform:"Web"}],["root absolute",{label:"x",platform:"web",root:"/etc"}],["root dotdot",{label:"x",platform:"web",root:"../x"}],
      ["root number",{label:"x",platform:"web",root:5}],["root backslash",{label:"x",platform:"web",root:"a\\b"}],["root null byte",{label:"x",platform:"web",root:"a\u0000b"}]])
    step("app create refused: "+name,await post(S,body),sysTree());
  step("app create refused: unknown project",await post("/api/project/ghost/designs/systems",{label:"x",platform:"web"}));
  for(const [name,body] of [["plain",{label:"Checkout App",platform:"web"}],["again (suffix)",{label:"Checkout App",platform:"web"}],["third",{label:"Checkout App",platform:"mobile",root:"apps/m"}],
      ["root dot-slash",{label:"Dotted",platform:"web",root:"./apps//web/"}],["root null",{label:"Nulled",platform:"web",root:null}],
      ["label only emoji",{label:"🎉🎉",platform:"web"}],["label punctuation",{label:"  ---  ",platform:"web"}],["explicit id",{label:"Named",platform:"web",id:"my-app"}],
      ["explicit id again",{label:"Named",platform:"web",id:"my-app"}],["explicit id invalid",{label:"Named Bad",platform:"web",id:"My App"}],
      ["explicit id reserved",{label:"Named Res",platform:"web",id:"systems"}],["explicit id default",{label:"Default Again",platform:"mobile",root:"apps/x",id:"default"}],
      ["label 80 units",{label:"é".repeat(90),platform:"web"}],["label with astral",{label:"😀".repeat(50),platform:"web"}],["long id",{label:"l",platform:"web",id:"a".repeat(63)}],
      ["long id again",{label:"l",platform:"web",id:"a".repeat(63)}],["long id 3",{label:"l",platform:"web",id:"a".repeat(63)}],
      ["extra fields",{label:"Extra",platform:"web",builtFrom:{commit:"abc",at:"x"},evil:1}]])
    step("app create: "+name,await post(S,body),sysTree());
  step("apps: list after create",await call("GET",S));

  for(const [name,raw] of [["array","[]"],["bad json","{"],["null","null"]])
    step("app update refused: body "+name,await call("PATCH",S+"/app-a",{raw}));
  step("app update refused: bad id",await call("PATCH",S+"/BAD",{body:{label:"x"}}));
  step("app update refused: bad id, bad body",await call("PATCH",S+"/BAD",{raw:"[]"}));
  step("app update refused: unknown id",await call("PATCH",S+"/nobody",{body:{label:"x"}}),sysTree());
  step("app update refused: ghost without system.json",await call("PATCH",S+"/ghost",{body:{label:"x"}}),sysTree());
  step("app update refused: blank label",await call("PATCH",S+"/app-a",{body:{label:"  "}}));
  step("app update refused: label number",await call("PATCH",S+"/app-a",{body:{label:5}}));
  step("app update refused: label null",await call("PATCH",S+"/app-a",{body:{label:null}}));
  step("app update refused: bad root",await call("PATCH",S+"/app-a",{body:{root:"/abs"}}));
  step("app update refused: root null",await call("PATCH",S+"/app-a",{body:{root:null}}));
  step("app update refused: bad platform",await call("PATCH",S+"/app-a",{body:{platform:"tv"}}));
  step("app update refused: platform null",await call("PATCH",S+"/app-a",{body:{platform:null}}));
  step("app update refused: unknown project",await call("PATCH","/api/project/ghost/designs/systems/app-a",{body:{label:"x"}}));
  step("app update: nothing changes",await call("PATCH",S+"/app-a",{body:{}}),sysTree()["app-a/system.json"]);
  step("app update: keeps builtFrom",await call("PATCH",S+"/app-a",{body:{label:"  App\tA 2 ",platform:"web",root:"apps/a2/",ignored:1}}),sysTree()["app-a/system.json"]);
  step("app update: tolerant read of a damaged file",await call("PATCH",S+"/zeta",{body:{label:"Zeta fixed"}}),sysTree()["zeta/system.json"]);
  step("app update: label from an oversized file",await call("PATCH",S+"/big",{body:{platform:"web"}}));
  step("app update: default with no file",await call("PATCH",S+"/default",{body:{label:"Main",platform:"mobile",root:"ignored"}}),sysTree());
  step("app update: default again",await call("PATCH",S+"/default",{body:{label:"Main 2"}}),sysTree()["default/system.json"]);
  step("app: after updates",await call("GET",S+"/app-a"));
  step("apps: list after updates",await call("GET",S));

  step("app delete refused: no confirm",await call("DELETE",S+"/lower"));
  step("app delete refused: wrong confirm",await call("DELETE",S+"/lower?confirm=upper"));
  step("app delete refused: default",await call("DELETE",S+"/default?confirm=default"));
  step("app delete refused: default, no confirm",await call("DELETE",S+"/default"));
  step("app delete refused: bad id",await call("DELETE",S+"/BAD?confirm=BAD"));
  step("app delete refused: unknown",await call("DELETE",S+"/nobody?confirm=nobody"));
  step("app delete refused: no system.json but a folder",await call("DELETE",S+"/ghost?confirm=ghost&deleteFiles=1"),sysTree());
  step("app delete refused: unknown project",await call("DELETE","/api/project/ghost/designs/systems/lower?confirm=lower"));
  mkdirSync(side.path+"/designs/real-sys",{recursive:true});
  symlinkSync(side.path+"/designs/real-sys",side.path+"/designs/systems/linkedsys");
  step("app delete refused: symlinked app",await call("DELETE",S+"/linkedsys?confirm=linkedsys&deleteFiles=1"),sysTree());
  step("app delete: declaration only",await call("DELETE",S+"/app-a?confirm=app-a"),sysTree());
  step("app delete: declaration again",await call("DELETE",S+"/app-a?confirm=app-a"),sysTree());
  step("app delete: files too",await call("DELETE",S+"/lower?confirm=lower&deleteFiles=1"),sysTree());
  step("app delete: deleteFiles=true is not 1",await call("DELETE",S+"/upper?confirm=upper&deleteFiles=true"),sysTree());
  step("apps: list after deletes",await call("GET",S));

  // ---- staleness: a real repository, deterministic commits ----
  const repo=side.path+"/apps/gitapp";
  mkdirSync(repo,{recursive:true});
  const gitEnv={...process.env,GIT_AUTHOR_NAME:"t",GIT_AUTHOR_EMAIL:"t@t",GIT_COMMITTER_NAME:"t",GIT_COMMITTER_EMAIL:"t@t",GIT_AUTHOR_DATE:"2026-01-01T00:00:00Z",GIT_COMMITTER_DATE:"2026-01-01T00:00:00Z",GIT_CONFIG_GLOBAL:"/dev/null",GIT_CONFIG_SYSTEM:"/dev/null"};
  const git=(...a)=>execFileSync("git",a,{cwd:repo,env:gitEnv,encoding:"utf8"}).trim();
  const commit=(msg,files)=>{for(const [f,t] of Object.entries(files)){mkdirSync((repo+"/"+f).replace(/\/[^/]*$/,""),{recursive:true});writeFileSync(repo+"/"+f,t);}git("add","-A");git("commit","-q","-m",msg);return git("rev-parse","HEAD");};
  const declare=(id,commitId,root="apps/gitapp")=>{mkdirSync(side.path+"/designs/systems/"+id,{recursive:true});
    writeFileSync(side.path+"/designs/systems/"+id+"/system.json",JSON.stringify({label:id,root,platform:"web",...(commitId?{builtFrom:{commit:commitId,at:"2026-05-06T07:08:09.000Z"}}:{})}));};
  git("init","-q","-b","main");
  const c1=commit("one",{"README.md":"a"});
  declare("st-same",c1);declare("st-none",null);declare("st-badcommit","deadbee");declare("st-noroot","abcdef1","apps/missing");
  mkdirSync(side.path+"/apps/plain",{recursive:true});declare("st-plain",c1,"apps/plain");declare("st-root",c1,".");
  step("stale: unknown app",await call("GET",S+"/nobody/stale"));
  step("stale: bad id",await call("GET",S+"/BAD/stale"));
  step("stale: unknown project",await call("GET","/api/project/ghost/designs/systems/st-same/stale"));
  step("stale: no builtFrom",await call("GET",S+"/st-none/stale"));
  step("stale: default app",await call("GET",S+"/default/stale"));
  step("stale: same commit",await call("GET",S+"/st-same/stale"));
  step("stale: commit git cannot find",await call("GET",S+"/st-badcommit/stale"));
  step("stale: root is not a repository",await call("GET",S+"/st-plain/stale"));
  step("stale: root folder missing",await call("GET",S+"/st-noroot/stale"));
  step("stale: root of the project",await call("GET",S+"/st-root/stale"));
  const c2=commit("two",{"src/a.txt":"a"});
  step("stale: one plain file",await call("GET",S+"/st-same/stale"));
  const files={};for(let i=0;i<10;i++)files["ui/c"+i+".tsx"]="x";for(let i=0;i<9;i++)files["ui/d"+i+".TSX"]="x";
  commit("nineteen",files);
  step("stale: 19 UI files",await call("GET",S+"/st-same/stale"));
  const c4=commit("twenty",{"ui/x.css":"x"});
  step("stale: 20 UI files",await call("GET",S+"/st-same/stale"));
  declare("st-theme",c4);const c5=commit("theme",{"design/tokens.json":"{}"});
  step("stale: theme word in a path",await call("GET",S+"/st-theme/stale"));
  declare("st-bound",c5);const c6=commit("notes",{"src/Theme_notes.txt":"x","src/théme.txt":"x","src/other.md":"x"});
  step("stale: no word boundary",await call("GET",S+"/st-bound/stale"));
  declare("st-partial",c6);const c7=commit("partial",{"styles/_vars.scss":"x"});
  step("stale: scss partial",await call("GET",S+"/st-partial/stale"));
  declare("st-tw",c7);commit("tailwind",{"web/Tailwind.Config.TS":"x"});
  step("stale: tailwind config, case-insensitive",await call("GET",S+"/st-tw/stale"));
  declare("st-sub",c1,"apps/gitapp/src");
  step("stale: root is a subfolder",await call("GET",S+"/st-sub/stale"));
  step("stale: a repeat is not cached wrongly",await call("GET",S+"/st-same/stale"));
  for(const [m,u] of [["PUT",S],["DELETE",S],["POST",S+"/app-b"],["PUT",S+"/app-b"],["POST",S+"/app-b/stale"],["DELETE",S+"/app-b/stale"],["PATCH",S+"/app-b/showcase"],["PATCH",S]])
    step("app route method: "+m+" "+u.replace(D,""),await call(m,u,m==="GET"?{}:{body:{}}));

  // ---- showcase ----
  step("showcase: unknown app",await call("POST",S+"/nobody/showcase"));
  step("showcase: bad id",await call("POST",S+"/BAD/showcase"));
  step("showcase: unknown project",await call("POST","/api/project/ghost/designs/systems/default/showcase"));
  step("showcase: long id makes an invalid slug",await call("POST",S+"/"+"a".repeat(63)+"/showcase"));
  step("showcase: default",await call("POST",S+"/default/showcase"),tree(side.path+"/designs/system-default"));
  step("showcase: default again",await call("POST",S+"/default/showcase"));
  step("showcase: app with tokens.css",await call("POST",S+"/beta/showcase"),tree(side.path+"/designs/system-beta"));
  writeFileSync(side.path+"/designs/systems/st-same/tokens.css",":root{}");
  declare("sc-html",null);writeFileSync(side.path+"/designs/systems/sc-html/system.json",JSON.stringify({label:'<b>"Q" & </title>',root:"apps/x",platform:"mobile"}));
  writeFileSync(side.path+"/designs/systems/sc-html/tokens.css",":root{}");
  step("showcase: escaped label, mobile, tokens",await call("POST",S+"/sc-html/showcase"),tree(side.path+"/designs/system-sc-html"));
  step("showcase: web app with tokens",await call("POST",S+"/st-same/showcase"),tree(side.path+"/designs/system-st-same"));
  step("showcase: apps: reflected in the design list",await call("GET",D));
  writeFileSync(side.path+"/designs/system-st-none","a file");
  step("showcase: a file in the way",await call("POST",S+"/st-none/showcase"));
  symlinkSync(side.path+"/designs/real-sys",side.path+"/designs/system-st-plain");
  step("showcase: a symlink in the way",await call("POST",S+"/st-plain/showcase"),sysTree()["st-plain/system.json"]);
  mkdirSync(side.path+"/designs/system-st-badcommit");
  step("showcase: folder already there without a manifest",await call("POST",S+"/st-badcommit/showcase"),tree(side.path+"/designs/system-st-badcommit"));
  step("apps: final list",await call("GET",S));
  step("designs: final list",await call("GET",D));

  // ---- a project whose designs/ cannot be trusted ----
  for(const [n,[name,make]] of [
    ["symlinked designs/",p=>{mkdirSync(side.outside+"/elsewhere/x",{recursive:true});writeFileSync(side.outside+"/elsewhere/x/index.html",INDEX);symlinkSync(side.outside+"/elsewhere",p+"/designs");}],
    ["designs is a file",p=>writeFileSync(p+"/designs","x")],
  ].entries()){
    const at=side.link+"-"+n;rmSync(at,{recursive:true,force:true});mkdirSync(at,{recursive:true});make(at);
    assert((await post("/api/projects",{name:"linked"+n,path:at})).status<300);
    const L="/api/project/linked"+n+"/designs";
    step(name+": list",await call("GET",L));
    step(name+": get",await call("GET",L+"/x"));
    step(name+": create",await post(L,{title:"x"}));
    step(name+": rename",await call("PATCH",L+"/x",{body:{title:"x"}}));
    step(name+": delete",await call("DELETE",L+"/x?confirm=x"));
  }
  return log;
}

// design:list_changed must reach another device after create, rename and delete (and only then).
async function events(side){
  const frames=[];
  const ws=new WebSocket("ws://127.0.0.1:"+side.port+"/ws/global?token="+encodeURIComponent(side.token));
  await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
  ws.onmessage=({data})=>{const f=JSON.parse(data);if(f.type==="design:list_changed")frames.push(f);};
  const D="/api/project/studio/designs";
  const call=(m,u,b)=>fetch(side.base+u,{method:m,headers:side.auth,body:b&&JSON.stringify(b)});
  const seen=[];
  const mark=async label=>{await sleep(300);seen.push([label,frames.length]);};
  await call("GET",D);await mark("list");
  await call("POST",D,{title:"Event design"});await mark("create");
  await call("POST",D,{title:""});await mark("refused create");
  await call("PATCH",D+"/event-design",{title:"Event renamed"});await mark("rename");
  await call("PATCH",D+"/ghost",{title:"x"});await mark("refused rename");
  await call("DELETE",D+"/event-design");await mark("refused delete");
  await call("DELETE",D+"/event-design?confirm=event-design");await mark("delete");
  await call("POST",D+"/systems",{label:"Event app",platform:"web"});await mark("app create");
  await call("PATCH",D+"/systems/event-app",{label:"Event app 2"});await mark("app update");
  await call("POST",D+"/systems/event-app/showcase");await mark("app showcase");
  await call("DELETE",D+"/systems/event-app?confirm=event-app&deleteFiles=1");await mark("app delete");
  ws.close();
  return {seen,frames:frames.map(f=>f.projectName)};
}

const logs=[],evs=[];
try{for(const side of sides){logs.push(await run(side));evs.push(await events(side));}}
catch(e){for(const f of ["/scratch/rust.log"])try{console.log("--- "+f+"\n"+readFileSync(f,"utf8").slice(-3000));}catch{}throw e;}
const [ts,rs]=logs;
assert.equal(ts.length,rs.length);
let failures=0;
for(let i=0;i<ts.length;i++){
  try{assert.deepEqual(rs[i],ts[i]);console.log("PASS",ts[i].name);}
  catch(e){
    failures++;
    console.log("FAIL",ts[i].name);
    console.log("  ts:",JSON.stringify(ts[i]).slice(0,1500));
    console.log("  rs:",JSON.stringify(rs[i]).slice(0,1500));
  }
}
try{assert.deepEqual(evs[1],evs[0]);console.log("PASS design:list_changed events");}
catch{failures++;console.log("FAIL design:list_changed events\n  ts:",JSON.stringify(evs[0]),"\n  rs:",JSON.stringify(evs[1]));}
assert.deepEqual(evs[0].seen.map(([l,n])=>n),[0,1,1,2,2,2,3,3,3,3,3],"TS reference sends one event per accepted create, rename and delete, none for apps");
// Documented deviation (docs/deviations.md): TS replaces an unreadable design.json, Rust refuses and preserves it.
const [tsDev,rsDev]=[sides[0].deviations,sides[1].deviations];
for(const slug of Object.keys(rsDev)){
  const t=tsDev[slug],r=rsDev[slug];
  console.log("DEVIATION",slug,"ts:",JSON.stringify(t),"rs:",JSON.stringify(r));
  try{
    assert.equal(r.status,409,slug);
    assert.equal(r.error,"design.json is a symlink, a folder or larger than 256 KiB, so it cannot be rewritten");
    assert.equal(r.preserved,true,slug+": Rust left the folder untouched");
    assert.equal(r.outsideTarget,true);
    assert.equal(r.stillListed,200);
    if(slug!=="dirmanifest"){assert.equal(t.status,200,slug+": TS rewrites it");assert.equal(t.preserved,false,slug+": TS replaced it");}
    assert.equal(t.outsideTarget,true,"neither server writes through the link");
  }catch(e){failures++;console.log("FAIL deviation",slug,e.message);}
}
if(failures){console.log(failures+" paired checks differ");process.exit(1);}
console.log("all "+(ts.length+1)+" paired checks match");
