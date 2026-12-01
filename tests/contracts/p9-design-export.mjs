// Paired fixture: the design export routes (GET export/html, GET export/zip), TS reference vs Rust.
// Every step's status, download headers and body (HTML text, or the zip's entry names, order and
// content) must match.
import assert from "node:assert/strict";
import {mkdirSync,writeFileSync,readFileSync,symlinkSync,rmSync} from "node:fs";
import {createHash} from "node:crypto";
import {inflateRawSync} from "node:zlib";
import {Database} from "bun:sqlite";

const sides=[];
for(const [name,port,home,file,lookup] of [
  ["ts",process.env.PPM_TS_PORT,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rs",process.env.PPM_RS_PORT,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]){
  assert(home.startsWith("/scratch/"));
  const db=new Database(home+"/"+file,{readonly:true});
  const {token}=db.query(lookup).get();
  db.close();
  sides.push({name,port,base:"http://127.0.0.1:"+port,token,path:"/tmp/export-"+port,outside:"/tmp/export-outside-"+port,auth:{Authorization:"Bearer "+token,"Content-Type":"application/json"}});
}
const sha=b=>createHash("sha256").update(b).digest("hex").slice(0,16);
const normalise=v=>{
  if(typeof v==="string")return v.replaceAll("/tmp/export-"+sides[0].port,"<project>").replaceAll("/tmp/export-"+sides[1].port,"<project>").replaceAll(encodeURIComponent("/tmp/export-"+sides[0].port),"<project>").replaceAll(encodeURIComponent("/tmp/export-"+sides[1].port),"<project>");
  if(Array.isArray(v))return v.map(normalise);
  if(v&&typeof v==="object")return Object.fromEntries(Object.entries(v).map(([k,x])=>[k,normalise(x)]));
  return v;
};
const HEADERS=["content-type","content-disposition","x-content-type-options","cache-control","x-ppm-export-warnings","x-ppm-export-warning-list"];

/** Entries of a zip in central-directory order: [name, content hash, size]. */
function unzip(buf){
  let eocd=buf.length-22;
  while(eocd>=0&&buf.readUInt32LE(eocd)!==0x06054b50)eocd--;
  assert(eocd>=0,"no end of central directory");
  const count=buf.readUInt16LE(eocd+10);
  let at=buf.readUInt32LE(eocd+16);
  const out=[];
  for(let i=0;i<count;i++){
    assert.equal(buf.readUInt32LE(at),0x02014b50);
    const method=buf.readUInt16LE(at+10),csize=buf.readUInt32LE(at+20),nlen=buf.readUInt16LE(at+28),xlen=buf.readUInt16LE(at+30),clen=buf.readUInt16LE(at+32),off=buf.readUInt32LE(at+42);
    const name=buf.toString("utf8",at+46,at+46+nlen);
    const dstart=off+30+buf.readUInt16LE(off+26)+buf.readUInt16LE(off+28);
    const raw=buf.subarray(dstart,dstart+csize);
    const data=method===0?raw:inflateRawSync(raw);
    out.push([name,sha(data),data.length]);
    at+=46+nlen+xlen+clen;
  }
  return out;
}

const PNG=Buffer.from("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c6360000002000001e221bc330000000049454e44ae426082","hex");
const HTML=(head="",body="<p>hi</p>")=>"<!doctype html>\n<html><head><title>T</title>"+head+"</head><body>"+body+"</body></html>\n";

async function run(side){
  const log=[];
  const call=async(method,url,{body}={})=>{
    const res=await fetch(side.base+url,{method,headers:side.auth,body:body===undefined?undefined:JSON.stringify(body)});
    const bytes=Buffer.from(await res.arrayBuffer().catch(()=>new ArrayBuffer(0)));
    const headers=Object.fromEntries(HEADERS.map(h=>[h,res.headers.get(h)]).filter(([,v])=>v!==null));
    return {status:res.status,headers,bytes};
  };
  const D="/api/project/studio/designs";
  const dir=side.path+"/designs/";
  const put=(slug,rel,data)=>{mkdirSync((dir+slug+"/"+rel).replace(/\/[^/]*$/,""),{recursive:true});writeFileSync(dir+slug+"/"+rel,data);};
  const shared=(rel,data)=>{mkdirSync((dir+rel).replace(/\/[^/]*$/,""),{recursive:true});writeFileSync(dir+rel,data);};
  const make=(slug,html=HTML(),manifest)=>{
    put(slug,"index.html",html);
    put(slug,"design.json",manifest??JSON.stringify({title:slug,createdAt:"2026-01-01T00:00:00.000Z"}));
  };
  const record=(name,res,kind)=>{
    let body;
    if(kind==="zip"&&res.status===200)body=unzip(res.bytes);
    else{
      const text=res.bytes.toString("utf8");
      try{body=JSON.parse(text);}catch{body=text.length>200000?"sha:"+sha(res.bytes)+" len:"+res.bytes.length:text;}
    }
    log.push({name,status:res.status,headers:normalise(res.headers),body:normalise(body)});
  };
  const html=async(name,slug,query="")=>record(name,await call("GET",D+"/"+slug+"/export/html"+query),"html");
  const zip=async(name,slug)=>record(name,await call("GET",D+"/"+slug+"/export/zip"),"zip");

  rmSync(side.path,{recursive:true,force:true});rmSync(side.outside,{recursive:true,force:true});
  mkdirSync(side.path,{recursive:true});mkdirSync(side.outside,{recursive:true});
  {const pr=await call("POST","/api/projects",{body:{name:"studio",path:side.path}});assert(pr.status<300,side.name+" "+pr.status);}
  mkdirSync(dir,{recursive:true});

  // ---- routing and entry validation ----
  record("html: unknown project",await call("GET","/api/project/ghost/designs/x/export/html"));
  record("zip: unknown project",await call("GET","/api/project/ghost/designs/x/export/zip"));
  record("html: unknown design",await call("GET",D+"/nope/export/html"));
  record("zip: unknown design",await call("GET",D+"/nope/export/zip"));
  record("html: bad slug",await call("GET",D+"/Bad_Slug/export/html"));
  record("zip: bad slug",await call("GET",D+"/Bad_Slug/export/zip"));
  record("html: POST is not a route",await call("POST",D+"/nope/export/html",{body:{}}));
  record("zip: POST is not a route",await call("POST",D+"/nope/export/zip",{body:{}}));
  make("v",HTML("","<p>v</p>"));
  put("v","other.html",HTML("","<p>other</p>"));
  put("v","sub/deep page.html","x");
  put("v","sub/page.htm",HTML("","<p>htm</p>"));
  put("v","readme.txt","text");
  put("v","plain.html",HTML("","<p>plain</p>"));
  await html("html: design's own entry","v");
  await html("html: entry other.html","v","?entry=other.html");
  await html("html: entry .htm in a folder","v","?entry=sub/page.htm");
  await html("html: entry named like the default","v","?entry=index.html");
  await html("html: entry first of two","v","?entry=other.html&entry=index.html");
  await html("html: entry with plus","v","?entry=other.html+");
  for(const e of ["","a","a.css","a.html.txt","../index.html","sub/../index.html","./index.html",".hidden/x.html",".x.html","sub//page.htm","/index.html","a b.html","a%20b.html","%2e%2e/index.html","index.html%00","a\\b.html","a:b.html","ö.html","x".repeat(195)+".html","x".repeat(200)+".html","readme.txt","missing.html","sub","sub/","index.HTML","index.html "]){
    await html("html refused: entry "+JSON.stringify(e).slice(0,40),"v","?entry="+encodeURIComponent(e));
  }
  await html("html: entry raw percent","v","?entry=%zz.html");
  await html("html: no value","v","?entry");
  await html("html: other query ignored","v","?foo=bar");
  put("v","dirpage.html/inner.txt","x");
  await html("html: entry is a folder","v","?entry=dirpage.html");
  put("v","link.html","x");rmSync(dir+"v/link.html");symlinkSync(side.outside+"/secret.html",dir+"v/link.html");writeFileSync(side.outside+"/secret.html",HTML("","<p>outside</p>"));
  await html("html: entry is a symlink","v","?entry=link.html");
  put("v","bad.html",Buffer.from([0x3c,0x70,0x3e,0xff,0xfe,0x3c,0x2f,0x70,0x3e]));
  await html("html: entry not UTF-8","v","?entry=bad.html");
  make("manifest-entry",HTML("","<p>idx</p>"),JSON.stringify({title:"m",entry:"home.html"}));
  put("manifest-entry","home.html",HTML("","<p>home</p>"));
  await html("html: entry from design.json","manifest-entry");
  make("manifest-missing",HTML(),JSON.stringify({title:"m",entry:"gone.html"}));
  await html("html: manifest entry missing","manifest-missing");
  make("manifest-bad",HTML(),JSON.stringify({title:"m",entry:"../x.html"}));
  await html("html: manifest entry unsafe","manifest-bad");
  make("manifest-broken",HTML(),"not json");
  await html("html: broken design.json","manifest-broken");
  make("manifest-none",HTML());rmSync(dir+"manifest-none/design.json");
  await html("html: no design.json","manifest-none");
  rmSync(dir+"manifest-none/index.html");
  await html("html: no entry file at all","manifest-none");

  // ---- filenames ----
  make("fname");put("fname","about.html",HTML("","<p>about</p>"));put("fname","index.htm",HTML("","<p>idx htm</p>"));put("fname","sub/index.html",HTML());put("fname","a.b.html",HTML());
  await html("name: index","fname","?entry=index.html");
  await html("name: about","fname","?entry=about.html");
  await html("name: index.htm","fname","?entry=index.htm");
  await html("name: nested index","fname","?entry=sub/index.html");
  await html("name: dotted","fname","?entry=a.b.html");

  // ---- charset ----
  make("cs1",HTML());await html("charset: added in head","cs1");
  make("cs2",HTML('<meta charset="iso-8859-1">'));await html("charset: kept","cs2");
  make("cs3",HTML('<meta http-equiv="Content-Type" content="text/html; charset=utf-8">'));await html("charset: http-equiv","cs3");
  make("cs4","<html><body><p>no head</p></body></html>");await html("charset: no head","cs4");
  make("cs5","<!doctype html><p>no html no head</p>");await html("charset: no html","cs5");
  make("cs6","<p>bare fragment</p>");await html("charset: no doctype","cs6");
  make("cs7","<!-- lead --><!DOCTYPE html><HTML><HEAD></HEAD><BODY>x</BODY></HTML>");await html("charset: comment and upper case","cs7");
  make("cs8","﻿"+HTML());await html("charset: BOM","cs8");
  make("cs9","<!doctype html>\r\n<html>\r\n<head>\r\n<title>x</title>\r\n</head>\r\n<body>\r\n<img src=\"a.png\">\r\n</body>\r\n</html>\r\n");put("cs9","a.png",PNG);await html("charset: CRLF","cs9");
  make("cs10","");await html("charset: empty file","cs10");
  make("cs11",'<!doctype html><html><head><title>t</title><meta name="x" content="y"></head><body></body></html>');await html("charset: other meta","cs11");
  make("cs12",'<!doctype html><html><head><!-- <meta charset="x"> --></head><body></body></html>');await html("charset: meta inside a comment","cs12");
  make("cs13",'<!doctype html><html lang="en"><head lang="en" class="x"></head></html>');await html("charset: head with attributes","cs13");
  make("cs14",'<!doctype html><html><template><head></head></template><body></body></html>');await html("charset: head in a template","cs14");

  // ---- stylesheets ----
  const CSS="body{background:url(bg.png);color:red}\n.a{background:url('bg.png#frag') no-repeat}\n.b{background:url( \"img/a b.png\" )}\n@font-face{src:url(f.woff2?v=1#x) format('woff2')}\n.c{background:url(https://example.com/x.png)}\n.d{background:url(data:image/png;base64,AAAA)}\n.e{background:url(missing.png)}\n.f{background:url(../outside.png)}\n.g{background:url(/abs.png)}\n.h{background:url(#frag)}\n";
  make("css",HTML('<link rel="stylesheet" href="style.css"><link rel="stylesheet" href="https://cdn.example.com/x.css"><link rel="stylesheet" href="missing.css"><link rel="stylesheet" media="print" href="print.css"><link rel="STYLESHEET alternate" href="alt.css"><link rel="preload" href="style.css">'));
  put("css","style.css",CSS);put("css","bg.png",PNG);put("css","img/a b.png",PNG);put("css","f.woff2",Buffer.from("wOF2xx"));put("css","print.css","p{color:blue}");put("css","alt.css","a{}");
  await html("css: link stylesheet with urls","css");
  make("css-import",HTML('<link rel="stylesheet" href="main.css">'));
  put("css-import","main.css","@import 'one.css';\n@import url(two.css);\n@import url('three.css') screen;\n@import \"https://x.test/r.css\";\n@IMPORT 'missing.css';\n@import url(../x.css);\nbody{x:y}");
  put("css-import","one.css",".one{background:url(i.png)}");put("css-import","two.css","@import 'sub/deep.css';.two{}");put("css-import","three.css",".three{}");put("css-import","sub/deep.css",".deep{background:url(../i.png)}\n.d2{background:url(local.png)}");put("css-import","sub/local.png",PNG);put("css-import","i.png",PNG);
  await html("css: nested @import","css-import");
  make("css-depth",HTML('<link rel="stylesheet" href="d0.css">'));
  for(let i=0;i<7;i++)put("css-depth","d"+i+".css","@import 'd"+(i+1)+".css';.l"+i+"{}");
  put("css-depth","d7.css",".last{}");
  await html("css: @import deeper than the limit","css-depth");
  make("css-cycle",HTML('<link rel="stylesheet" href="a.css">'));put("css-cycle","a.css","@import 'b.css';.a{}");put("css-cycle","b.css","@import 'a.css';.b{}");
  await html("css: @import cycle","css-cycle");
  make("css-close",HTML('<link rel="stylesheet" href="c.css">'));put("css-close","c.css","a::after{content:'</style><b>'}\n/* </STYLE> */");
  await html("css: closing style tag in the sheet","css-close");
  make("css-bom",HTML('<link rel="stylesheet" href="c.css">'));put("css-bom","c.css","﻿.x{background:url(a.png)}");put("css-bom","a.png",PNG);
  await html("css: BOM in the sheet","css-bom");
  make("css-bad",HTML('<link rel="stylesheet" href="c.css">'));put("css-bad","c.css",Buffer.from([0x61,0x7b,0xff,0x7d]));
  await html("css: sheet not UTF-8","css-bad");
  make("css-tricky",HTML('<link rel="stylesheet" href="c.css">'));
  put("css-tricky","c.css","a{b:URL(x.png)}c{d:url(  x.png  )}e{f:url(\"x.png\"}g{h:url('x.png)}i{j:url(x.png}k{l:url(x.png) url(x.png)}m{n:url(a)b)}@import'x.css';@import  url( x.css );@importurl(x.css);\n.u{background:url(x%20y.png)}.v{background:url(x%zz.png)}.w{background:url(./x.png)}.x{background:url(sub/../x.png)}.y{background:url(.hidden.png)}.z{background:url(sub/.h/x.png)}");
  put("css-tricky","x.png",PNG);put("css-tricky","x y.png",PNG);put("css-tricky","x.css","x{}");
  await html("css: unusual url() and @import forms","css-tricky");
  make("css-big",HTML('<link rel="stylesheet" href="c.css">'));put("css-big","c.css",".x{background:url(big.png)}");put("css-big","big.png",Buffer.alloc(11*1024*1024,1));
  await html("css: asset over the per-file limit","css-big");
  make("css-hidden",HTML('<link rel="stylesheet" href=".secret.css"><link rel="stylesheet" href="sub/.h/x.css"><link rel="stylesheet" href="a.txt"><link rel="stylesheet" href="link.css"><link rel="stylesheet" href="d.css">'));
  put("css-hidden",".secret.css","x{}");put("css-hidden","a.txt","x");put("css-hidden","sub/.h/x.css","x{}");
  symlinkSync(side.outside+"/out.css",dir+"css-hidden/link.css");writeFileSync(side.outside+"/out.css","o{}");
  mkdirSync(dir+"css-hidden/d.css");
  await html("css: hidden, wrong type, symlink and folder","css-hidden");

  // ---- scripts ----
  make("js",HTML('<script src="a.js"></script><script defer src="b.js"></script><script async src="c.js"></script><script type="module" src="m.js"></script><script src="https://cdn.example.com/x.js"></script><script src="missing.js"></script><script src="d.js" integrity="sha256-x" crossorigin="anonymous" charset="utf-8" class="k" data-x="a&quot;b"></script><script type="text/plain" src="e.js"></script><script src="f.js"/>',"<script src=\"g.js\"></script><script>var inline=1;</script><script type=\"module\">import a from './local.js';import('./dyn.js');import {b} from \"../up.js\";import 'bare';</script>"));
  put("js","a.js","var a='</script><p>';/* </SCRIPT> */");put("js","b.js","var b=1");put("js","c.js","var c=2");put("js","m.js","import {x} from './dep.js';\nimport * as y from \"../up/y.js\";\nexport {z} from './z.js';\nimport('./lazy.js');\nimport 'side.js';\nimport 'https://x.test/y.js';\nimport q from 'bare';\n");
  put("js","d.js","var d=1");put("js","e.js","var e=1");put("js","f.js","var f=1");put("js","g.js","var g=1");
  await html("js: classic, defer, async, module, attributes","js");
  make("js-bom",HTML('<script src="a.js"></script>'));put("js-bom","a.js","﻿var a=1");
  await html("js: BOM","js-bom");
  make("js-unclosed",HTML('<script src="a.js">'));put("js-unclosed","a.js","var a=1");
  await html("js: unclosed tag","js-unclosed");
  make("js-case",'<!doctype html><html><head><SCRIPT SRC="a.js"></SCRIPT><Script Defer Src="b.js"></Script></head><body></body></html>');put("js-case","a.js","var a=1");put("js-case","b.js","var b=1");
  await html("js: upper case tags","js-case");
  make("js-two",HTML('<script src="a.js" src="b.js"></script><script src=a.js defer></script><script defer="" src = "a.js" ></script>'));put("js-two","a.js","var a=1");put("js-two","b.js","var b=1");
  await html("js: duplicate and unquoted attributes","js-two");
  make("js-nested",HTML('<script src="sub/a.js"></script>'));put("js-nested","sub/a.js","import './b.js';");put("js-nested","sub/b.js","x");
  await html("js: script in a folder","js-nested");

  // ---- images and media ----
  make("img",HTML("",'<img src="a.png"><img src="a.png#frag"><img src="x y.png"><img src="x%20y.png"><img src="missing.png"><img src="https://x.test/a.png"><img src="data:image/png;base64,AAAA"><img src="//x.test/a.png"><img src="/abs.png"><img src="../up.png"><img src="a.unknown"><img src="a.PNG"><img src=\'a.png\'><img src=a.png><img src="a.png?v=2"><img src="">'));
  put("img","a.png",PNG);put("img","x y.png",PNG);put("img","a.unknown","zz");put("img","a.PNG",PNG);
  await html("img: src forms","img");
  make("srcset",HTML("",'<img srcset="a.png 1x, b.png 2x"><img srcset="a.png"><img srcset="  a.png  2x ,missing.png 3x"><img srcset="data:image/png;base64,AAAA 1x, a.png 2x"><img srcset="https://x.test/a.png 1x, a.png 2x"><picture><source srcset="b.png" type="image/png"><source src="c.png"><img src="a.png" srcset="b.png 1x"></picture><img srcset="a.png 100w,b.png 200w" sizes="50vw">'));
  put("srcset","a.png",PNG);put("srcset","b.png",PNG);put("srcset","c.png",PNG);
  await html("srcset: first candidate only","srcset");
  make("media",HTML("",'<video src="v.mp4" poster="p.png"><source src="v.webm"><track src="t.vtt"></video><audio src="s.mp3"><source src="s.ogg"></audio><video poster="https://x.test/p.png" src="https://x.test/v.mp4"></video><embed src="e.png"><iframe src="i.html"></iframe><input type="image" src="a.png"><object data="a.png"></object>'));
  for(const f of ["v.mp4","p.png","v.webm","t.vtt","s.mp3","s.ogg","e.png","a.png"])put("media",f,Buffer.from("media-"+f));
  put("media","i.html",HTML());
  await html("media: video, audio, source, track, others untouched","media");
  make("styleattr",HTML("",'<div style="background:url(a.png)">x</div><div style="background:URL(a.png);color:red">y</div><div style="background:url(&quot;a.png&quot;)">z</div><div style="color:red">w</div><div style=\'background:url("a.png")\'>q</div><div style="background:url(missing.png)">m</div><p style="background:url(https://x.test/a.png)"></p>'));put("styleattr","a.png",PNG);
  await html("style attribute urls","styleattr");
  make("styleel",HTML("<style>body{background:url(a.png)}\n@import 'x.css';</style>","<style media=\"print\">p{background:url(a.png)}</style><style>/* none */</style><style></style><style>a{}</style>"));put("styleel","a.png",PNG);put("styleel","x.css",".x{}");
  await html("style elements","styleel");
  make("template",HTML("","<template><img src=\"a.png\"><style>a{background:url(a.png)}</style></template><noscript><img src=\"a.png\"></noscript>"));put("template","a.png",PNG);
  await html("template and noscript","template");
  make("entities",HTML("",'<img src="a&amp;b.png"><img src="a&#46;png"><img alt="&lt;" src="a.png">'));put("entities","a&b.png",PNG);put("entities","a.png",PNG);
  await html("attribute entities","entities");
  make("unicode","<!doctype html><html><head><title>日本語 😀</title></head><body><p>é</p><img src=\"日本.png\"><img title=\"😀\" src=\"a.png\"></body></html>");put("unicode","日本.png",PNG);put("unicode","a.png",PNG);
  await html("non-ASCII source","unicode");
  make("broken","<!doctype html><html><head><title>t</title></head><body><div><img src=\"a.png\"><p>unclosed<img src=\"a.png\"></body>");put("broken","a.png",PNG);
  await html("unclosed elements","broken");
  make("order",HTML('<link rel="stylesheet" href="a.css"><script src="a.js"></script>','<img src="a.png"><img src="a.png">'));put("order","a.css","a{}");put("order","a.js","1");put("order","a.png",PNG);
  await html("same asset used twice","order");

  // ---- shared files through the aliases ----
  shared("tokens.css",":root{--c:#123;background:url(kit/t.png)}");shared("DESIGN.md","# d");shared("kit/app.css","k{}");shared("kit/t.png",PNG);shared("kit/.hidden","x");
  shared("systems/acme/system.json",'{"name":"acme"}');shared("systems/acme/theme.css","t{background:url(logo.png)}");shared("systems/acme/logo.png",PNG);shared("systems/acme/sub/x.css","x{}");
  make("alias",HTML('<link rel="stylesheet" href="../tokens.css"><link rel="stylesheet" href="../systems/default/tokens.css"><link rel="stylesheet" href="../systems/default/kit/app.css"><link rel="stylesheet" href="../systems/acme/theme.css"><link rel="stylesheet" href="../systems/acme/system.json"><link rel="stylesheet" href="../systems/acme/sub/x.css"><link rel="stylesheet" href="../systems/nope/x.css"><link rel="stylesheet" href="../systems/Bad_ID/x.css"><link rel="stylesheet" href="../systems/acme/.h.css"><link rel="stylesheet" href="../systems/acme/"><link rel="stylesheet" href="../systems"><link rel="stylesheet" href="../DESIGN.md"><link rel="stylesheet" href="../other/x.css"><link rel="stylesheet" href="../../x.css">'));
  await html("aliases: tokens.css and systems","alias");
  make("alias-css",HTML('<link rel="stylesheet" href="local.css">'));put("alias-css","local.css","@import '../tokens.css';@import '../systems/acme/theme.css';x{background:url(../systems/acme/logo.png)}y{background:url(../kit/t.png)}");
  await html("aliases: inside a stylesheet","alias-css");
  make("alias-sub",HTML('<link rel="stylesheet" href="sub/page.css">'));put("alias-sub","sub/page.css","x{background:url(../../tokens.css)}@import '../../systems/acme/theme.css';");
  await html("aliases: from a folder","alias-sub");

  // ---- budgets and warning header ----
  make("budget",HTML("",["a","b","c","d","e"].map(n=>'<img src="'+n+'.png">').join("")));
  for(const n of ["a","b","c","d","e"])put("budget",n+".png",Buffer.alloc(9*1024*1024,n.charCodeAt(0)));
  await html("budget: total limit is used up","budget");
  make("warnings",HTML("",Array.from({length:80},(_, i)=>'<img src="missing-image-with-a-fairly-long-name-number-'+i+'-'+"x".repeat(150)+'.png">').join("")));
  await html("warnings: header keeps what fits","warnings");
  make("warnings-few",HTML("",'<img src="gone.png"><img src="../up.png"><img src="日本語-ファイル.png">'));
  await html("warnings: few, encoded","warnings-few");
  make("warnings-long",HTML("",'<img src="'+"y".repeat(400)+'.png">'));
  await html("warnings: entry cut at 200","warnings-long");
  make("warnings-emoji",HTML("",'<img src="'+"😀".repeat(120)+'.png">'));
  await html("warnings: emoji cut by length","warnings-emoji");

  // ---- zip ----
  make("z1",HTML("<link rel=\"stylesheet\" href=\"style.css\">"));put("z1","style.css","a{}");put("z1","sub/x.png",PNG);put("z1","sub/deeper/y.txt","y");put("z1","Zed.txt","z");put("z1","a-first.txt","a");put("z1","é.txt","e");put("z1","B.txt","b");put("z1","_u.txt","u");
  put("z1",".hidden","h");put("z1",".design/comments.json","c");put("z1","sub/.dot/x.txt","d");put("z1","sub/.dotfile","d");
  symlinkSync(side.outside+"/secret.txt",dir+"z1/link.txt");writeFileSync(side.outside+"/secret.txt","secret");
  symlinkSync(side.outside,dir+"z1/linkdir");
  put("z1","empty/.keep","k");
  await zip("zip: plain design","z1");
  rmSync(dir+"tokens.css");rmSync(dir+"DESIGN.md");
  await zip("zip: no shared files","z1");
  shared("tokens.css",":root{}");shared("DESIGN.md","# d");
  await zip("zip: shared files","z1");
  make("z2",HTML("<link rel=\"stylesheet\" href=\"../systems/acme/theme.css\">"));
  await zip("zip: referenced app","z2");
  make("z3",HTML("<link rel=\"stylesheet\" href=\"../systems/default/tokens.css\">"));put("z3","app.js","import '../systems/default/kit/app.css'");
  await zip("zip: referenced default app","z3");
  make("z4",HTML("<link rel=\"stylesheet\" href=\"../systems/nope/x.css\">"));put("z4","a.css","@import '../systems/acme/x.css';@import '../systems/acme/y.css';@import '../systems/-bad/y.css';@import '../systems/Acme/y.css';");put("z4","b.mjs","import '../systems/acme/z.js'");put("z4","c.txt","../systems/acme/");
  await zip("zip: references to apps that are missing, repeated, invalid or in the wrong file type","z4");
  put("z4","big.css",Buffer.concat([Buffer.alloc(600*1024,32),Buffer.from("@import '../systems/acme/x.css'")]));
  await zip("zip: a file over the scan limit is not scanned","z4");
  shared("kit/sub/k.css","k{}");shared("kit/.h/k.css","k{}");
  make("z5",HTML("<link rel=\"stylesheet\" href=\"../systems/default/tokens.css\">"));
  await zip("zip: default kit with a nested folder","z5");
  make("z6",HTML());rmSync(dir+"z6/index.html");rmSync(dir+"z6/design.json");writeFileSync(dir+"z6/.only","x");
  await zip("zip: only hidden files","z6");
  make("z7",HTML());for(let i=0;i<5000;i++)put("z7","f/"+String(i).padStart(4,"0")+".txt","x");
  await zip("zip: more than the file limit","z7");
  make("z8",HTML());for(let i=0;i<4990;i++)put("z8","f/"+String(i).padStart(4,"0")+".txt","x");
  await zip("zip: just under the file limit","z8");
  make("z9",HTML());put("z9","big.png",Buffer.alloc(3*1024*1024,7));put("z9","rnd.bin",Buffer.from(Array.from({length:1000},(_, i)=>(i*131)%251)));
  put("z9","empty.txt","");
  await zip("zip: sizes and an empty file","z9");
  make("z10",HTML());mkdirSync(side.outside+"/real",{recursive:true});writeFileSync(side.outside+"/real/x.txt","x");
  mkdirSync(dir+"z10/sub",{recursive:true});
  await zip("zip: a design that is a plain folder","z10");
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
  if(typeof a==="string"&&typeof b==="string"){let i=0;while(i<a.length&&a[i]===b[i])i++;return path+" differs at "+i+": ts=..."+JSON.stringify(a.slice(Math.max(0,i-60),i+160))+" rs=..."+JSON.stringify(b.slice(Math.max(0,i-60),i+160));}
  if(a&&b&&typeof a==="object"&&typeof b==="object"){for(const k of new Set([...Object.keys(a),...Object.keys(b)])){const d=firstDiff(a[k],b[k],path+"."+k);if(d)return d;}return null;}
  return path+": ts="+JSON.stringify(a)?.slice(0,900)+" rs="+JSON.stringify(b)?.slice(0,900);
};
for(let i=0;i<ts.length;i++){
  try{assert.deepEqual(rs[i],ts[i]);console.log("PASS",ts[i].name);}
  catch(e){failures++;console.log("FAIL",ts[i].name);console.log("  "+firstDiff(ts[i],rs[i]));}
}
const dist={};for(const e of ts)dist[e.status]=(dist[e.status]||0)+1;console.log("TS status distribution",JSON.stringify(dist));
if(process.env.EXPORT_VERBOSE)for(const e of ts)console.log("  ",e.status,e.name,JSON.stringify(e.body).slice(0,200));
if(failures){console.log(failures+" paired checks differ");process.exit(1);}
console.log("all "+ts.length+" paired checks match");
